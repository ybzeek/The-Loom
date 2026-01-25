use anyhow::Result;
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::PathBuf;
use humansize::{format_size, DECIMAL};
use prettytable::{Table, Row, Cell, row}; 

/// Loom Size Analyzer: Dissect archive to find entropy leaks
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// The .loom file to analyze
    #[arg(short, long)]
    file: PathBuf,
}

use std::collections::HashMap;
use serde_json::Value;

struct Stats {
    count: usize,
    bytes: usize,
}

fn main() -> Result<()> {
    let args = Args::parse();
    
    // Load ZSTD Dictionary
    let zstd_dict_data = std::fs::read("zstd_dictionary").unwrap_or_default();
    
    let path = &args.file;
    if !path.exists() {
        anyhow::bail!("File not found: {:?}", path);
    }
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);

    // Skip Header
    let mut header = [0u8; 16];
    reader.read_exact(&mut header)?;

    // Statistics Buckets
    let mut stats_json = Stats { count: 0, bytes: 0 };
    let mut json_breakdown: HashMap<String, Stats> = HashMap::new();

    let mut stats_like = Stats { count: 0, bytes: 0 }; // Type 1
    let mut stats_post = Stats { count: 0, bytes: 0 }; // Type 2
    let mut stats_follow = Stats { count: 0, bytes: 0 }; // Type 3/5
    let mut stats_repost = Stats { count: 0, bytes: 0 }; // Type 4
    let mut stats_delete = Stats { count: 0, bytes: 0 }; // Type 6
    
    // We also want to track "Overhead" (Timestamps, IDs) vs "Payload"
    let mut total_overhead_bytes = 0;
    let mut total_payload_bytes = 0;

    let mut blocks = 0;

    loop {
        // [Timestamp u64] [LoomID u32] [Length u32]
        let mut block_header = [0u8; 16];
        if reader.read_exact(&mut block_header).is_err() { break; }
        
        let len = u32::from_be_bytes(block_header[12..16].try_into().unwrap()) as usize;
        let mut compressed = vec![0u8; len];
        reader.read_exact(&mut compressed)?;
        
        blocks += 1;
        total_overhead_bytes += 16; // The wrapper per block
        total_payload_bytes += len;

        // Decompress to analyze internal distribution
        let mut decoder = zstd::stream::Decoder::with_dictionary(std::io::Cursor::new(&compressed), &zstd_dict_data)?;
        let mut decompressed = Vec::new(); // In memory
        if decoder.read_to_end(&mut decompressed).is_ok() {
             let mut cursor = std::io::Cursor::new(decompressed);
             let end = cursor.get_ref().len() as u64;
             
             while cursor.position() < end {
                 let start_pos = cursor.position();
                 
                 let mut type_byte = [0u8; 1];
                 if cursor.read_exact(&mut type_byte).is_err() { break; }
                 
                 // Standard LBF Header (Auth+Time) - 12 bytes
                 let mut common = [0u8; 12];
                 cursor.read_exact(&mut common)?;

                 match type_byte[0] {
                     1 => { // Like
                         // TargetID(4) + CIDlen(2) + CID + RkeyLen(2) + Rkey
                         // Skip Target
                         cursor.set_position(cursor.position() + 4); 
                         // Read CID
                         let mut clen = [0u8; 2]; cursor.read_exact(&mut clen)?;
                         let c_sz = u16::from_be_bytes(clen) as u64;
                         cursor.set_position(cursor.position() + c_sz);
                         // Read Rkey
                         let mut rlen = [0u8; 2]; cursor.read_exact(&mut rlen)?;
                         let r_sz = u16::from_be_bytes(rlen) as u64;
                         cursor.set_position(cursor.position() + r_sz);

                         let size = (cursor.position() - start_pos) as usize;
                         stats_like.count += 1;
                         stats_like.bytes += size;
                     },
                     4 => { // Repost
                         // Same as Like
                         cursor.set_position(cursor.position() + 4); 
                         let mut clen = [0u8; 2]; cursor.read_exact(&mut clen)?;
                         let c_sz = u16::from_be_bytes(clen) as u64;
                         cursor.set_position(cursor.position() + c_sz);
                         let mut rlen = [0u8; 2]; cursor.read_exact(&mut rlen)?;
                         let r_sz = u16::from_be_bytes(rlen) as u64;
                         cursor.set_position(cursor.position() + r_sz);

                         let size = (cursor.position() - start_pos) as usize;
                         stats_repost.count += 1;
                         stats_repost.bytes += size;
                     },
                     3 | 5 => { // Follow/Block
                        // Target(4)
                        cursor.set_position(cursor.position() + 4);
                        let size = (cursor.position() - start_pos) as usize;
                        stats_follow.count += 1;
                        stats_follow.bytes += size;
                     },
                     2 => { // Post
                        // Flags(1)
                        cursor.set_position(cursor.position() + 1);
                        // Rkey
                        let mut rklen = [0u8; 1]; cursor.read_exact(&mut rklen)?;
                        cursor.set_position(cursor.position() + (rklen[0] as u64));
                        // Text
                        let mut tlen = [0u8; 2]; cursor.read_exact(&mut tlen)?;
                        let t_sz = u16::from_be_bytes(tlen) as u64;
                        cursor.set_position(cursor.position() + t_sz);
                        
                        // Let's implement full parse logic:
                        // We are at end of text.
                        // Go back to Flags.
                        let end_of_text = cursor.position();
                        let flags_pos = start_pos + 1 + 12; // Type(1) + Common(12)
                        cursor.set_position(flags_pos);
                        let mut f = [0u8; 1]; cursor.read_exact(&mut f)?;
                        
                        cursor.set_position(end_of_text); // Restore

                        if (f[0] & 0x01) != 0 {
                            // Link to Root
                            let mut l = [0u8; 1]; cursor.read_exact(&mut l)?;
                            cursor.set_position(cursor.position() + (l[0] as u64));
                            // Link to Parent
                            let mut l2 = [0u8; 1]; cursor.read_exact(&mut l2)?;
                            cursor.set_position(cursor.position() + (l2[0] as u64));
                        }
                        
                        if (f[0] & 0x02) != 0 {
                            // Facets
                            let mut c = [0u8; 1]; cursor.read_exact(&mut c)?;
                            let count = c[0] as usize;
                            for _ in 0..count {
                                // Start(2) + End(2) + Type(1)
                                cursor.set_position(cursor.position() + 5);
                                // We need to read Type to know how much to skip... wait
                                // I skipped Type. I need to go back 1 byte.
                                cursor.set_position(cursor.position() - 1);
                                let mut t = [0u8; 1]; cursor.read_exact(&mut t)?;
                                match t[0] {
                                    0 => { cursor.set_position(cursor.position() + 4); }, // Mention ID
                                    1 => {
                                        let mut l = [0u8; 2]; cursor.read_exact(&mut l)?;
                                        let sz = u16::from_be_bytes(l) as u64;
                                        cursor.set_position(cursor.position() + sz);
                                    },
                                    2 => {
                                        let mut l = [0u8; 1]; cursor.read_exact(&mut l)?;
                                        cursor.set_position(cursor.position() + (l[0] as u64));
                                    },
                                    _ => {}
                                }
                            }
                        }
                        
                        if (f[0] & 0x04) != 0 {
                            // Embed (LBF v5)
                            skip_embed(&mut cursor).ok();
                        }
                        
                        let size = (cursor.position() - start_pos) as usize;
                        stats_post.count += 1;
                        stats_post.bytes += size;
                     },
                     6 => { // Delete
                        // Col(1) + RkeyLen(1) + Rkey
                        cursor.set_position(cursor.position() + 1);
                        let mut l = [0u8; 1]; cursor.read_exact(&mut l)?;
                        cursor.set_position(cursor.position() + (l[0] as u64));
                        
                        let size = (cursor.position() - start_pos) as usize;
                        stats_delete.count += 1;
                        stats_delete.bytes += size;
                     },
                     7 => { // ThreadGate
                        // RkeyLen(1) + Rkey
                        let mut l = [0u8; 1]; cursor.read_exact(&mut l)?;
                        cursor.set_position(cursor.position() + (l[0] as u64));
                        
                        let size = (cursor.position() - start_pos) as usize;
                        stats_post.count += 1; // Group gates with posts
                        stats_post.bytes += size;
                     },
                     8 => { // Profile
                         // DisplayName (u16+bytes)
                         let mut l = [0u8; 2]; cursor.read_exact(&mut l)?;
                         let len = u16::from_be_bytes(l) as i64;
                         cursor.seek(std::io::SeekFrom::Current(len))?;
                         
                         // Description (u16+bytes)
                         cursor.read_exact(&mut l)?;
                         let len = u16::from_be_bytes(l) as i64;
                         cursor.seek(std::io::SeekFrom::Current(len))?;
                         
                         // Avatar (u16+bytes)
                         cursor.read_exact(&mut l)?;
                         let len = u16::from_be_bytes(l) as i64;
                         cursor.seek(std::io::SeekFrom::Current(len))?;
                         
                         // Banner (u16+bytes)
                         cursor.read_exact(&mut l)?;
                         let len = u16::from_be_bytes(l) as i64;
                         cursor.seek(std::io::SeekFrom::Current(len))?;
                         
                         let size = (cursor.position() - start_pos) as usize;
                         // Add to stats_follow since we don't have a profile bucket, or make new one? 
                         // For now let's reuse stats_follow or just ignore counting properly
                         // Actually let's make a new one. But I don't want to change struct.
                         // Reuse stats_follow is fine, it's "Graph" related.
                         stats_follow.count += 1; 
                         stats_follow.bytes += size;
                     },
                     9 => { // PostGate
                         // Post URI
                         let mut l = [0u8; 2]; cursor.read_exact(&mut l)?;
                         let len = u16::from_be_bytes(l) as i64;
                         cursor.seek(std::io::SeekFrom::Current(len))?;
                         
                         // Detached URIs
                         let mut c = [0u8; 1]; cursor.read_exact(&mut c)?;
                         let count = c[0];
                         for _ in 0..count {
                             cursor.read_exact(&mut l)?;
                             let len = u16::from_be_bytes(l) as i64;
                             cursor.seek(std::io::SeekFrom::Current(len))?;
                         }
                         
                         let size = (cursor.position() - start_pos) as usize;
                         stats_post.count += 1;
                         stats_post.bytes += size;
                     },
                     0 | _ => { // JSON
                        let mut l = [0u8; 4];
                        cursor.read_exact(&mut l)?;
                        let sz = u32::from_be_bytes(l) as u64;
                        
                        let mut buf = vec![0u8; sz as usize];
                        if let Err(e) = cursor.read_exact(&mut buf) {
                            eprintln!("Error reading JSON payload #{} of size {} at pos {}: {}", stats_json.count, sz, cursor.position(), e);
                            break; // Stop parsing this block
                        }
                        
                        // Parse to find collection
                        let collection = if let Ok(v) = serde_json::from_slice::<Value>(&buf) {
                            v.get("commit")
                             .and_then(|c| c.get("collection"))
                             .and_then(|s| s.as_str())
                             .unwrap_or("unknown")
                             .to_string()
                        } else {
                            "parse_error".to_string()
                        };

                        if stats_json.count < 5 {
                            println!("Sample JSON ({}): {}", stats_json.count, String::from_utf8_lossy(&buf));
                        }
                        
                        let size = (cursor.position() - start_pos) as usize;
                        stats_json.count += 1;
                        stats_json.bytes += size;

                        let entry = json_breakdown.entry(collection).or_insert(Stats { count: 0, bytes: 0 });
                        entry.count += 1;
                        entry.bytes += size;
                     }
                 }
             }
        }
    }
    
    let total_events = stats_json.count + stats_like.count + stats_post.count + stats_follow.count + stats_repost.count + stats_delete.count;
    let total_uncompressed_bytes = stats_json.bytes + stats_like.bytes + stats_post.bytes + stats_follow.bytes + stats_repost.bytes + stats_delete.bytes;

    println!("Analysis of: {:?}", args.file);
    println!("Total Blocks: {}", blocks);
    println!("Total Events: {}", total_events);
    println!("Archive Size: {}", format_size(total_overhead_bytes + total_payload_bytes, DECIMAL));
    println!("Compression Factor: {:.2}x (vs Raw LBF)", total_uncompressed_bytes as f64 / total_payload_bytes as f64);
    println!("");

    let mut table = Table::new();
    table.add_row(row!["Type", "Count", "Count %", "Raw Vol", "Vol %", "Avg Size"]);
    
    let mut add_row = |name: &str, s: &Stats| {
        if s.count > 0 {
            table.add_row(row![
                name,
                s.count,
                format!("{:.1}%", (s.count as f64 / total_events as f64) * 100.0),
                format_size(s.bytes, DECIMAL),
                format!("{:.1}%", (s.bytes as f64 / total_uncompressed_bytes as f64) * 100.0),
                format!("{} B", s.bytes / s.count)
            ]);
        }
    };

    add_row("Like (LBF)", &stats_like);
    add_row("Repost (LBF)", &stats_repost);
    add_row("Post (LBF)", &stats_post);
    add_row("Follow (LBF)", &stats_follow);
    add_row("Delete (LBF)", &stats_delete);
    add_row("JSON (Waitlist)", &stats_json);

    table.printstd();

    if !json_breakdown.is_empty() {
        println!("\nJSON Fallback Breakdown:");
        let mut json_table = Table::new();
        json_table.add_row(row!["Collection", "Count", "Volume", "Avg Size"]);
        // Sort by volume descending
        let mut entries: Vec<_> = json_breakdown.iter().collect();
        entries.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes));

        for (coll, s) in entries {
             json_table.add_row(row![
                coll,
                s.count,
                format_size(s.bytes, DECIMAL),
                format!("{} B", s.bytes / s.count)
             ]);
        }
        json_table.printstd();
    }

    Ok(())
}

fn skip_embed<R: std::io::Read + std::io::Seek>(cursor: &mut R) -> Result<()> {
    let mut type_b = [0u8; 1];
    if cursor.read_exact(&mut type_b).is_err() { return Ok(()); }
    
    match type_b[0] {
        1 => { // Quote
             // Target(4)
             cursor.seek(std::io::SeekFrom::Current(4))?;
             // CidLen(2)
             let mut b = [0u8; 2]; cursor.read_exact(&mut b)?;
             let len = u16::from_be_bytes(b) as i64;
             cursor.seek(std::io::SeekFrom::Current(len))?;
             // RkeyLen(2)
             cursor.read_exact(&mut b)?;
             let len = u16::from_be_bytes(b) as i64;
             cursor.seek(std::io::SeekFrom::Current(len))?;
        },
        2 => { // Images
            let mut b = [0u8; 1]; cursor.read_exact(&mut b)?; // count
            let count = b[0];
            for _ in 0..count {
                 // AltLen(2) + Alt
                 let mut b2 = [0u8; 2]; cursor.read_exact(&mut b2)?;
                 let len = u16::from_be_bytes(b2) as i64;
                 cursor.seek(std::io::SeekFrom::Current(len))?;
                 
                 // LinkLen(2) + Link
                 cursor.read_exact(&mut b2)?;
                 let len = u16::from_be_bytes(b2) as i64;
                 cursor.seek(std::io::SeekFrom::Current(len))?;
                 
                 // Aspect(4)
                 cursor.seek(std::io::SeekFrom::Current(4))?;
            }
        },
        3 => { // External
             // Uri, Title, Desc
             let mut b2 = [0u8; 2]; 
             for _ in 0..3 {
                 cursor.read_exact(&mut b2)?;
                 let len = u16::from_be_bytes(b2) as i64;
                 cursor.seek(std::io::SeekFrom::Current(len))?;
             }
             // Thumb
             cursor.read_exact(&mut b2)?;
             let len = u16::from_be_bytes(b2) as i64;
             cursor.seek(std::io::SeekFrom::Current(len))?;
        },
        4 => { // RecordWithMedia
             skip_embed(cursor)?;
             skip_embed(cursor)?;
        },
        5 => { // Video
             // Link
             let mut b = [0u8; 2]; cursor.read_exact(&mut b)?;
             let len = u16::from_be_bytes(b) as i64;
             cursor.seek(std::io::SeekFrom::Current(len))?;
             
             // Aspect(4)
             cursor.seek(std::io::SeekFrom::Current(4))?;
             
             // Alt
             cursor.read_exact(&mut b)?;
             let len = u16::from_be_bytes(b) as i64;
             cursor.seek(std::io::SeekFrom::Current(len))?;
        },
        _ => {}
    }
    Ok(())
}