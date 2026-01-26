use anyhow::Result;
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::PathBuf;
use loom_core::archive::{LoomHeader, LoomFooter, IdentityTable, LOOM_VERSION_V5};
use humansize::{format_size, DECIMAL};
use std::time::Instant;
use rayon::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The Loom Grep: High-speed search for .loom archives
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// The search term (text content)
    #[arg(index = 1)]
    query: Option<String>,

    /// Filter by DID (e.g., did:plc:...)
    #[arg(long)]
    did: Option<String>,

    /// Filter by Collection (e.g., app.bsky.feed.like, app.bsky.feed.post)
    #[arg(long)]
    collection: Option<String>,

    /// Path to a specific .loom file (optional, defaults to auto-discovery in archives/)
    #[arg(short, long)]
    file: Option<PathBuf>,

    /// Show full JSON output for matches (default is summary)
    #[arg(short, long)]
    verbose: bool,
}

/// DID resolver for v4/v5 compatibility
struct DIDResolver {
    embedded_table: Option<IdentityTable>,
}

impl DIDResolver {
    fn lookup_did(&self, id: u32) -> Option<String> {
        if let Some(table) = &self.embedded_table {
            if let Some(did) = table.get_did(id) {
                return Some(did.to_string());
            }
        }
        None
    }
    
    fn lookup_id(&self, did: &str) -> Option<u32> {
        if let Some(table) = &self.embedded_table {
            return table.get_id(did);
        }
        None
    }
}

fn main() -> Result<()> {
    let args = Args::parse();

    // Identify Files
    let mut files = Vec::new();
    if let Some(f) = args.file {
        files.push(f);
    } else {
        // Auto-discover
        let paths: Vec<_> = std::fs::read_dir("archives")?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|e| e == "loom").unwrap_or(false))
            .collect();
        files = paths;
    }

    if files.is_empty() {
        eprintln!("⚠️ No .loom files found to search.");
        return Ok(());
    }

    println!("🔎 Searching {} archive files...", files.len());
    if let Some(q) = &args.query { println!("   Query: '{}'", q); }
    if let Some(d) = &args.did { println!("   DID:   '{}'", d); }
    if let Some(c) = &args.collection { println!("   Collection: '{}'", c); }
    
    let zstd_dict_data = std::fs::read("zstd_dictionary").unwrap_or_default();
    let start_time = Instant::now();
    
    let matches = AtomicUsize::new(0);
    let scanned_events = AtomicUsize::new(0);
    let scanned_bytes = AtomicUsize::new(0);

    files.par_iter().for_each(|path| {
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("Error opening {:?}: {}", path, e);
                return;
            }
        };
        let mut reader = BufReader::new(file);
        
        // Parse header
        let header = match LoomHeader::read(&mut reader) {
            Ok(h) => h,
            Err(_) => return,
        };
        
        // Load identity table based on version
        let resolver = if header.version >= LOOM_VERSION_V5 && header.has_identity_table() {
            match reader.seek(SeekFrom::End(-(LoomFooter::SIZE as i64))) {
                Ok(_) => {},
                Err(_) => return,
            }
            let footer = match LoomFooter::read(&mut reader) {
                Ok(f) => f,
                Err(_) => return,
            };
            
            if footer.identity_table_offset == 0 {
                return;
            }
            
            if reader.seek(SeekFrom::Start(footer.identity_table_offset)).is_err() {
                return;
            }
            let mut compressed = vec![0u8; footer.identity_table_len as usize];
            if reader.read_exact(&mut compressed).is_err() {
                return;
            }
            
            let table = match IdentityTable::decompress(&compressed) {
                Ok(t) => t,
                Err(_) => return,
            };
            
            if reader.seek(SeekFrom::Start(16)).is_err() {
                return;
            }
            
            DIDResolver {
                embedded_table: Some(table),
            }
        } else {
            // v4 not supported
            eprintln!("⚠️ File {:?} is v{} (not v5), skipping", path.file_name().unwrap(), header.version);
            return;
        };

        // Calculate shuttles end position
        let shuttles_end = if header.version >= LOOM_VERSION_V5 && header.has_identity_table() {
            if reader.seek(SeekFrom::End(-(LoomFooter::SIZE as i64))).is_err() {
                return;
            }
            let footer = match LoomFooter::read(&mut reader) {
                Ok(f) => f,
                Err(_) => return,
            };
            if reader.seek(SeekFrom::Start(16)).is_err() {
                return;
            }
            Some(footer.identity_table_offset)
        } else {
            None
        };

        // Pre-resolve target DID to ID if filtering by DID
        let target_did_id = if let Some(d) = &args.did {
            resolver.lookup_id(d)
        } else {
            None
        };

        loop {
            if let Some(end_pos) = shuttles_end {
                let current_pos = match reader.stream_position() {
                    Ok(p) => p,
                    Err(_) => break,
                };
                if current_pos >= end_pos {
                    break;
                }
            }
            
            let mut ts_bytes = [0u8; 8];
            if reader.read_exact(&mut ts_bytes).is_err() { break; }
            
            let mut id_bytes = [0u8; 4];
            if reader.read_exact(&mut id_bytes).is_err() { break; }
            
            let mut len_bytes = [0u8; 4];
            if reader.read_exact(&mut len_bytes).is_err() { break; }
            let len = u32::from_be_bytes(len_bytes) as usize;
            
            let mut payload = vec![0u8; len];
            if reader.read_exact(&mut payload).is_err() { break; }
            
            scanned_bytes.fetch_add(len + 16, Ordering::Relaxed);
            
            // Decompress
            let mut decoder = match zstd::stream::Decoder::with_dictionary(Cursor::new(&payload), &zstd_dict_data) {
                Ok(d) => d,
                Err(_) => continue,
            };
            let mut decompressed = Vec::new();
            if decoder.read_to_end(&mut decompressed).is_err() {
                continue;
            }
            
            // Parse Records
            let mut cursor = Cursor::new(decompressed);
            while cursor.position() < cursor.get_ref().len() as u64 {
                let mut type_byte = [0u8; 1];
                if cursor.read_exact(&mut type_byte).is_err() { break; }
                
                let mut auth_bytes = [0u8; 4];
                if cursor.read_exact(&mut auth_bytes).is_err() { break; }
                let auth_id = u32::from_be_bytes(auth_bytes);
                
                let mut time_bytes = [0u8; 8];
                if cursor.read_exact(&mut time_bytes).is_err() { break; }
                let time_us = u64::from_be_bytes(time_bytes);
                
                scanned_events.fetch_add(1, Ordering::Relaxed);
                
                // Filter by DID if specified
                if let Some(target_id) = target_did_id {
                    if auth_id != target_id {
                        // Skip this record - wrong author
                        // We need to skip past it
                        match type_byte[0] {
                            1 | 4 => { // Like, Repost
                                let mut skip = [0u8; 4]; let _ = cursor.read_exact(&mut skip);
                                let mut cid_len_b = [0u8; 2]; if cursor.read_exact(&mut cid_len_b).is_err() { break; }
                                let mut cid = vec![0u8; u16::from_be_bytes(cid_len_b) as usize];
                                let _ = cursor.read_exact(&mut cid);
                                let mut rkey_len_b = [0u8; 2]; if cursor.read_exact(&mut rkey_len_b).is_err() { break; }
                                let mut rkey = vec![0u8; u16::from_be_bytes(rkey_len_b) as usize];
                                let _ = cursor.read_exact(&mut rkey);
                            },
                            3 | 5 => { // Follow, Block
                                let mut skip = [0u8; 4]; let _ = cursor.read_exact(&mut skip);
                            },
                            2 => { // Post - complex, skip
                                break; // Too complex to skip, just move to next block
                            },
                            _ => break,
                        }
                        continue;
                    }
                }
                
                let author_did = resolver.lookup_did(auth_id).unwrap_or_else(|| format!("UNKNOWN_ID:{}", auth_id));
                
                // Determine collection type
                let collection = match type_byte[0] {
                    1 => "app.bsky.feed.like",
                    2 => "app.bsky.feed.post",
                    3 => "app.bsky.graph.follow",
                    4 => "app.bsky.feed.repost",
                    5 => "app.bsky.graph.block",
                    _ => "unknown",
                };
                
                // Filter by collection if specified
                if let Some(target_col) = &args.collection {
                    if !collection.contains(target_col.as_str()) {
                        // Skip this record
                        match type_byte[0] {
                            1 | 4 => {
                                let mut skip = [0u8; 4]; let _ = cursor.read_exact(&mut skip);
                                let mut cid_len_b = [0u8; 2]; if cursor.read_exact(&mut cid_len_b).is_err() { break; }
                                let mut cid = vec![0u8; u16::from_be_bytes(cid_len_b) as usize];
                                let _ = cursor.read_exact(&mut cid);
                                let mut rkey_len_b = [0u8; 2]; if cursor.read_exact(&mut rkey_len_b).is_err() { break; }
                                let mut rkey = vec![0u8; u16::from_be_bytes(rkey_len_b) as usize];
                                let _ = cursor.read_exact(&mut rkey);
                            },
                            3 | 5 => {
                                let mut skip = [0u8; 4]; let _ = cursor.read_exact(&mut skip);
                            },
                            2 => { break; },
                            _ => break,
                        }
                        continue;
                    }
                }
                
                // Extract text for posts if doing text search
                let mut text = String::new();
                if type_byte[0] == 2 { // Post
                    let mut flags = [0u8; 1];
                    if cursor.read_exact(&mut flags).is_err() { break; }
                    
                    let mut rkey_len_b = [0u8; 1];
                    if cursor.read_exact(&mut rkey_len_b).is_err() { break; }
                    let mut _post_rkey = vec![0u8; rkey_len_b[0] as usize];
                    if cursor.read_exact(&mut _post_rkey).is_err() { break; }
                    
                    let mut text_len_b = [0u8; 2];
                    if cursor.read_exact(&mut text_len_b).is_err() { break; }
                    let mut text_bytes = vec![0u8; u16::from_be_bytes(text_len_b) as usize];
                    if cursor.read_exact(&mut text_bytes).is_err() { break; }
                    text = String::from_utf8_lossy(&text_bytes).to_string();
                    
                    // Skip rest of post structure
                    // Too complex, just break here
                }
                
                // Text query matching
                if let Some(query) = &args.query {
                    if !text.to_lowercase().contains(&query.to_lowercase()) {
                        break; // Doesn't match query, skip block
                    }
                }
                
                // We have a match!
                let m_count = matches.fetch_add(1, Ordering::Relaxed) + 1;
                let filename = path.file_name().unwrap().to_string_lossy();
                let time_str = chrono::DateTime::from_timestamp(time_us as i64 / 1_000_000, (time_us % 1_000_000 * 1000) as u32)
                    .unwrap_or_default()
                    .format("%Y-%m-%d %H:%M:%S");
                
                if args.verbose {
                    println!("[{}] Match #{}: {} at {} by {}", filename, m_count, collection, time_str, author_did);
                    if !text.is_empty() {
                        println!("  Text: {}", text.chars().take(200).collect::<String>());
                    }
                } else {
                    let preview = if !text.is_empty() {
                        format!(": {}", text.chars().take(60).collect::<String>())
                    } else {
                        String::new()
                    };
                    println!("[{}] Match #{}: {}{}", filename, m_count, collection, preview);
                }
                
                break; // Move to next block after first match in this block
            }
        }
    });
    
    let duration = start_time.elapsed();
    let total_matches = matches.load(Ordering::Relaxed);
    let total_events = scanned_events.load(Ordering::Relaxed);
    let total_bytes = scanned_bytes.load(Ordering::Relaxed);

    println!("--------------------------------------------------");
    println!("Found {} matches in {} events.", total_matches, total_events);
    println!("Scanned {} in {:.2}s ({}/s)", format_size(total_bytes, DECIMAL), duration.as_secs_f64(), format_size((total_bytes as f64 / duration.as_secs_f64()) as u64, DECIMAL));

    Ok(())
}
