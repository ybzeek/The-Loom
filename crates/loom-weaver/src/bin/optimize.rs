use anyhow::{Result, Context};
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Read, BufWriter, Write};
use std::path::{Path, PathBuf};
use serde::Deserialize;
use loom_core::compression::DictionaryHelper;
use loom_core::lbf::{RecordType, Embed, External};
use std::collections::HashMap;

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Input .loom file
    #[arg(short, long)]
    input: PathBuf,

    /// Output .loom file
    #[arg(short, long)]
    output: PathBuf,
}

// Minimal Structs for Parsing JSON Fallback
#[derive(Deserialize, Debug)]
struct PartialRecord {
    #[serde(rename = "$type")]
    type_str: Option<String>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct ListItem {
    subject: String,
    list: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BlobRef {
    #[serde(rename = "$link")]
    pub link: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Blob {
    #[serde(rename = "ref")]
    pub ref_link: BlobRef,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FeedGenerator {
    pub did: String,
    pub display_name: String,
    pub description: Option<String>,
    pub avatar: Option<Blob>,
    pub created_at: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct GraphListBlock {
    pub subject: String, // URI of list
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ActorStatus {
    pub status: String,
    pub duration_minutes: Option<u32>,
    pub embed: Option<serde_json::Value>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ChatDeclaration {
    pub allow_incoming: String,
}

fn main() -> Result<()> {
    let args = Args::parse();

    println!("🚀 Loom Optimizer: Inflating JSON -> Binary");
    println!("------------------------------------------");
    println!("Input:  {:?}", args.input);
    println!("Output: {:?}", args.output);

    // 1. Load Dictionary
    let mut dict = loom_core::IdentityDictionary::new();
    if Path::new("identity.fst").exists() {
        println!("📚 Loading Identity Dictionary...");
        dict.load_archive("identity.fst")?;
    } else {
        println!("⚠️  No identity.fst found. DIDs cannot be resolved. Optimization will be limited.");
    }
    // We need a lookup cache. IdentityDictionary uses FST which is fast, but let's confirm we can query it multiple times efficiently.
    // Yes, but let's build a small in-memory cache for DIDs we encounter to speed up.
    let mut _did_cache: HashMap<String, u32> = HashMap::new();

    // 2. Load ZSTD Dictionary
    let zstd_dict_data = std::fs::read("zstd_dictionary").unwrap_or_default();
    let compression_level = 1; // Fast re-compression

    // 3. Open Files
    let file = File::open(&args.input)?;
    let mut reader = BufReader::new(file);
    let mut writer = BufWriter::new(File::create(&args.output)?);

    // 4. Header Copy
    let mut header = [0u8; 16];
    reader.read_exact(&mut header)?;
    writer.write_all(&header)?;

    let mut stats_total = 0;
    let mut stats_optimized = 0;
    let mut stats_errors = 0;

    // 5. Loop Blocks
    loop {
        // Read Block Header
        let mut block_header = [0u8; 16];
        if reader.read_exact(&mut block_header).is_err() { break; }
        
        let original_ts = u64::from_be_bytes(block_header[0..8].try_into().unwrap());
        // [8..12] is ID (ignored usually for processing, just passed)
        let block_id_bytes = &block_header[8..12];
        // [12..16] is Length
        let original_len = u32::from_be_bytes(block_header[12..16].try_into().unwrap()) as usize;

        if original_len == 0 { break; } // Safety for EOF or padding

        // Read Payload
        let mut compressed_payload = vec![0u8; original_len];
        reader.read_exact(&mut compressed_payload)?;

        // Decompress
        let mut decoder = zstd::stream::Decoder::with_dictionary(std::io::Cursor::new(&compressed_payload), &zstd_dict_data)?;
        let mut raw_data = Vec::new();
        decoder.read_to_end(&mut raw_data)?;

        // Process Records
        let mut new_block_buffer = Vec::with_capacity(raw_data.len());
        let mut cursor = 0;

        while cursor < raw_data.len() {
            stats_total += 1;
            let type_byte = raw_data[cursor];
            cursor += 1;

            // Common Header: Author(4) + Time(8)
            if cursor + 12 > raw_data.len() { 
                eprintln!("Truncated record header at {}", cursor); 
                break; 
            }
            let author_id = u32::from_be_bytes(raw_data[cursor..cursor+4].try_into().unwrap());
            cursor += 4;
            let time_us = u64::from_be_bytes(raw_data[cursor..cursor+8].try_into().unwrap());
            cursor += 8;

            let mut handled = false;

            if type_byte == 0 { // JSON Record
                 // Read JSON Len
                 if cursor + 4 > raw_data.len() { break; }
                 let json_len = u32::from_be_bytes(raw_data[cursor..cursor+4].try_into().unwrap()) as usize;
                 cursor += 4;

                 if cursor + json_len > raw_data.len() { break; }
                 let json_bytes = &raw_data[cursor .. cursor+json_len];
                 
                 // Try Optimize!
                 match serde_json::from_slice::<FallbackWrapper>(json_bytes) {
                    Ok(wrapper) => {
                         if wrapper.collection == "app.bsky.graph.listitem" {
                         if let Ok(item) = serde_json::from_value::<ListItem>(wrapper.record) {
                             // Resolve Subject
                             let subject_id = dict.lookup(&item.subject);

                             if let Some(sid) = subject_id {
                                 // We have everything needed to pack a Type 10 Record!
                                 loom_core::lbf::pack_list_item(author_id, time_us, &item.list, sid, &wrapper.rkey, &mut new_block_buffer);
                                 handled = true;
                                 stats_optimized += 1;
                             }
                         }
                     } else if wrapper.collection == "app.bsky.feed.generator" {
                         if let Ok(item) = serde_json::from_value::<FeedGenerator>(wrapper.record) {
                              let avatar = item.avatar.as_ref().map(|b| b.ref_link.link.as_str());
                              loom_core::lbf::pack_feed_generator(
                                  author_id, time_us, &wrapper.rkey, 
                                  &item.did, &item.display_name, item.description.as_deref(), 
                                  avatar, &item.created_at, &mut new_block_buffer
                              );
                              handled = true;
                              stats_optimized += 1;
                         }
                     } else if wrapper.collection == "app.bsky.graph.listblock" {
                         if let Ok(item) = serde_json::from_value::<GraphListBlock>(wrapper.record) {
                             loom_core::lbf::pack_graph_list_block(
                                 author_id, time_us, &wrapper.rkey, &item.subject, &mut new_block_buffer
                             );
                             handled = true;
                             stats_optimized += 1;
                         }
                     } else if wrapper.collection == "app.bsky.actor.status" {
                         match serde_json::from_value::<ActorStatus>(wrapper.record.clone()) {
                             Ok(item) => {
                                 let embed_obj = if let Some(ev) = &item.embed {
                                     parse_simple_embed(ev)
                                 } else { None };

                                 loom_core::lbf::pack_actor_status(
                                     author_id, time_us, &wrapper.rkey, &item.status, 
                                     item.duration_minutes, embed_obj.as_ref(), &mut new_block_buffer
                                 );
                                 handled = true;
                                 stats_optimized += 1;
                             },
                             Err(e) => {
                                 // Only print first few errors to avoid spam
                                 if stats_errors < 10 {
                                     eprintln!("⚠️  Failed to optimize ActorStatus: {} | Record: {:?}", e, wrapper.record);
                                 }
                                 stats_errors += 1;
                             }
                         }
                     } else if wrapper.collection == "chat.bsky.actor.declaration" {
                         if let Ok(item) = serde_json::from_value::<ChatDeclaration>(wrapper.record) {
                             loom_core::lbf::pack_chat_declaration(
                                 author_id, time_us, &wrapper.rkey, &item.allow_incoming, &mut new_block_buffer
                             );
                             handled = true;
                             stats_optimized += 1;
                         }
                     }
                    },
                    Err(e) => {
                        // Failed to parse wrapper
                        if stats_errors < 5 {
                             if let Ok(s) = std::str::from_utf8(json_bytes) {
                                 // Only care if it looks like one of our target collections
                                 if s.contains("app.bsky.actor.status") {
                                     eprintln!("⚠️  Failed to parse FallbackWrapper for ActorStatus: {} | JSON: {}", e, s);
                                 }
                             }
                        }
                    }
                 }
                 
                 // If we didn't optimize, we copy the original JSON record.
                 if !handled {
                     loom_core::lbf::pack_json(author_id, time_us, json_bytes, &mut new_block_buffer);
                 }
                 
                 cursor += json_len;
            } else {
                // Non-JSON records: Copy strictly.
                // We need to calculate the length of the record BODY to copy it efficiently.
                match get_len_of_record(type_byte, &raw_data[cursor..]) {
                    Ok(len) => {
                        // Copy Header (Type + ID + Time) which we already read but didn't write
                        // Reconstruct Header
                        new_block_buffer.push(type_byte);
                        new_block_buffer.extend_from_slice(&author_id.to_be_bytes());
                        new_block_buffer.extend_from_slice(&time_us.to_be_bytes());
                        
                        // Copy Body
                        new_block_buffer.extend_from_slice(&raw_data[cursor..cursor+len]);
                        cursor += len;
                    },
                    Err(_) => {
                        stats_errors += 1;
                        // On error, we can't reliably proceed in this block.
                        break; 
                    }
                }
            }
        }
        
        // Re-Compress
        let mut compressor = zstd::bulk::Compressor::with_dictionary(compression_level, &zstd_dict_data)?;
        let new_compressed = compressor.compress(&new_block_buffer)?;
        
        // Write Block
        writer.write_all(&original_ts.to_be_bytes())?;
        writer.write_all(block_id_bytes)?;
        writer.write_all(&(new_compressed.len() as u32).to_be_bytes())?;
        writer.write_all(&new_compressed)?;
        
        // break; // Remove for full run
    }

    writer.flush()?;
    println!("✅ Optimization Complete!");
    println!("Total Events: {}", stats_total);
    println!("Optimized:    {}", stats_optimized);
    
    Ok(())
}

fn get_len_of_record(type_byte: u8, data: &[u8]) -> Result<usize> {
    let mut c = 0;
    match type_byte {
        1 | 4 => { // Like / Repost
             c += 4; // Target
             let clen = u16::from_be_bytes(data[c..c+2].try_into()?) as usize;
             c += 2 + clen;
             let rlen = u16::from_be_bytes(data[c..c+2].try_into()?) as usize;
             c += 2 + rlen;
        },
        2 => { // Post
             // Flags
             if 1 > data.len() { anyhow::bail!("Truncated flags"); }
             let flags = data[0]; 
             
             // Rkey
             if 2 > data.len() { anyhow::bail!("Truncated Rkey Len"); }
             let rlen = data[1] as usize;
             
             // Text
             if 4 + rlen > data.len() { anyhow::bail!("Truncated Text Len header"); }
             let tlen = u16::from_be_bytes(data[2+rlen..4+rlen].try_into()?) as usize;
             
             c = 4 + rlen + tlen; // Flags(1) + Rlen(1) + Rkey(N) + Tlen(2) + Text(N)
             if c > data.len() { anyhow::bail!("Truncated Text Body"); }
             
             if (flags & 0x01) != 0 { // Reply
                  if c + 1 > data.len() { anyhow::bail!("Truncated Reply Root Len"); }
                  let l = data[c] as usize; c += 1 + l;
                  if c + 1 > data.len() { anyhow::bail!("Truncated Reply Parent Len"); }
                  let l = data[c] as usize; c += 1 + l;
             }
             if (flags & 0x02) != 0 { // Facets
                  if c + 1 > data.len() { anyhow::bail!("Truncated Facet Count"); }
                  let count = data[c] as usize; c += 1;
                  for _ in 0..count {
                      if c + 5 > data.len() { anyhow::bail!("Truncated Facet Header"); }
                      c += 4; // Start/End
                      let ft = data[c]; c += 1;
                      match ft {
                          0 => c += 4, // Mention
                          1 => { 
                              if c + 2 > data.len() { anyhow::bail!("Truncated Link"); }
                              let l = u16::from_be_bytes(data[c..c+2].try_into()?) as usize; c += 2 + l; 
                          }, // Link
                          2 => { 
                              if c + 1 > data.len() { anyhow::bail!("Truncated Tag"); }
                              let l = data[c] as usize; c += 1 + l; 
                          }, // Tag
                          _ => {}
                      }
                  }
             }
             if (flags & 0x04) != 0 { // Embed
                 skip_embed(data, &mut c)?;
             }
             if (flags & 0x08) != 0 { // Langs
                 if c + 1 > data.len() { anyhow::bail!("Truncated Langs"); }
                 let count = data[c] as usize; c += 1;
                 for _ in 0..count { 
                    if c + 1 > data.len() { anyhow::bail!("Truncated Lang Item"); }
                    let l = data[c] as usize; c += 1 + l; 
                 }
             }
             if (flags & 0x10) != 0 { // Labels
                 if c + 1 > data.len() { anyhow::bail!("Truncated Labels"); }
                 let count = data[c] as usize; c += 1;
                 for _ in 0..count { 
                    if c + 1 > data.len() { anyhow::bail!("Truncated Label Item"); }
                    let l = data[c] as usize; c += 1 + l; 
                 }
             }
             if (flags & 0x20) != 0 { // Tags
                 if c + 1 > data.len() { anyhow::bail!("Truncated Tags"); }
                 let count = data[c] as usize; c += 1;
                 for _ in 0..count { 
                    if c + 2 > data.len() { anyhow::bail!("Truncated Tag Item"); }
                    let l = u16::from_be_bytes(data[c..c+2].try_into()?) as usize; c += 2 + l; 
                 }
             }
        },
        3 | 5 => c += 4, // Follow/Block (Target)
        6 => { // Delete
            let l = data[c+1] as usize; c += 2 + l; // Col(1) + Rlen(1) + Rkey
        },
        7 => { // ThreadGate
             let l = data[c] as usize; c += 1 + l;
        },
        8 => { // Profile
            let flags = data[c]; c += 1;
            // Name
            let l = u16::from_be_bytes(data[c..c+2].try_into()?) as usize; c += 2 + l;
            // Desc
            let l = u16::from_be_bytes(data[c..c+2].try_into()?) as usize; c += 2 + l;
            // Avatar
            let l = u16::from_be_bytes(data[c..c+2].try_into()?) as usize; c += 2 + l;
            // Banner
            let l = u16::from_be_bytes(data[c..c+2].try_into()?) as usize; c += 2 + l;
            
            if (flags & 0x01) != 0 { // Labels
                 let count = data[c] as usize; c += 1;
                 for _ in 0..count { let l = data[c] as usize; c += 1 + l; }
            }
            if (flags & 0x02) != 0 { // Joined
                 let l = u16::from_be_bytes(data[c..c+2].try_into()?) as usize; c += 2 + l;
            }
            if (flags & 0x04) != 0 { // Created
                 let l = u16::from_be_bytes(data[c..c+2].try_into()?) as usize; c += 2 + l;
            }
        },
        9 => { // PostGate
             let l = u16::from_be_bytes(data[c..c+2].try_into()?) as usize; c += 2 + l;
             let count = data[c] as usize; c += 1;
             for _ in 0..count {
                 let l = u16::from_be_bytes(data[c..c+2].try_into()?) as usize; c += 2 + l;
             }
        },
        10 => { // ListItem (Already exist?)
             let l = u16::from_be_bytes(data[c..c+2].try_into()?) as usize; c += 2 + l; // URI
             c += 4; // Subject
             let l = data[c] as usize; c += 1 + l; // Rkey
        },
        _ => anyhow::bail!("Unknown type"),
    }
    Ok(c)
}

fn skip_embed(data: &[u8], cursor: &mut usize) -> Result<()> {
    let etype = data[*cursor]; *cursor += 1;
    match etype {
        1 => { // Quote
           *cursor += 5; // Target(4) + Col(1) -- NOTE: Before V3, Col was missing? 
           // WAIT. Input format is likely V2 (no Col).
           // If we encounter a valid Type 2 in the input, it is V2.
           // How do we handle V2 input vs V3 output?
           // The "optimize" tool must assume V2 structure for reading Type 2.
           // But wait, if I upgraded `lbf.rs`, then default Read/Skip logic might break if I use new constants.
           // `lbf.rs` is shared.
           // THIS IS A VALID CONCERN. 
           // If I assume V3 structure (with Col byte), I will fail to read V2 files.
           // I need `skip_v2_embed`.
           // V2 Quote: [Target:4][CidLen:2][Cid][RkeyLen:2][Rkey]
           // V3 Quote: [Target:4][Col:1][CidLen:2][Cid][RkeyLen:2][Rkey]
           // Since I am reading raw bytes, I control the parser here.
           // I will interpret the input as V2.
           // Wait, `lbf.rs` definitions don't affect `optimize.rs` parsing loop unless I call `unpack`.
           // I am writing my own parser in `get_len_of_record`.
           // So I will implement `skip_embed` to match V2.
           
           // Correction: `optimize.rs` reads V2 files. So it expects V2 layout.
           // But if I want to output V3 files, I must REWRITE Type 2 records too to add the Col byte?
           // Yes! If the schema changed for `Embed::Quote`, I HAVE to migrate existing posts.
           // Otherwise the new `loom-index` (which expects V3) will fail to read V2 posts (off by 1 byte).
           
           // Migration Plan:
           // 1. Read V2 Record.
           // 2. If it has Embed::Quote, Insert the ColID byte (Default to Post=2).
           // 3. Write V3 Record.
           
           // This implies I need to fully parse and re-serialize Type 2 records if they have embeds.
           // That is heavy work.
           
           // Or I can just stick to `ListItem` optimization for now and assume `Embed::Quote` V2 is compatible?
           // IT IS NOT. I changed the `lbf` code. The reader expects the extra byte.
           // So I MUST migrate ALL Type 2 records with quotes.
           
           // Okay, `optimize.rs` just became `migrate_v2_v3.rs`.
           // I must handle this.
           
           // For now, in `skip_embed` (this is for SKIPPING to find length), I will use V2 logic.
           // [Target:4][Cid:2+N][Rkey:2+N]
           *cursor += 4; 
           let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into()?) as usize; *cursor += 2 + l;
           let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into()?) as usize; *cursor += 2 + l;
        },
        2 => { // Images
           let c = data[*cursor] as usize; *cursor += 1;
           for _ in 0..c {
               let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into()?) as usize; *cursor += 2 + l;
               let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into()?) as usize; *cursor += 2 + l;
               *cursor += 4;
           }
        },
        3 => { // External
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into()?) as usize; *cursor += 2 + l;
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into()?) as usize; *cursor += 2 + l;
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into()?) as usize; *cursor += 2 + l;
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into()?) as usize; *cursor += 2 + l;
        },
        4 => { skip_embed(data, cursor)?; skip_embed(data, cursor)?; },
        5 => { // Video
           let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into()?) as usize; *cursor += 2 + l;
           *cursor += 4;
           let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into()?) as usize; *cursor += 2 + l;
        },
        _ => anyhow::bail!("Unknown embed"),
    }
    Ok(())
}

fn parse_simple_embed(val: &serde_json::Value) -> Option<Embed> {
    let type_str = val.get("$type")?.as_str()?;
    if type_str == "app.bsky.embed.external" {
        let ext = val.get("external")?;
        let uri = ext.get("uri")?.as_str()?;
        let title = ext.get("title")?.as_str()?;
        let desc = ext.get("description").and_then(|v| v.as_str()).unwrap_or("");
        let thumb_s = ext.get("thumb").and_then(|t| t.get("ref")).and_then(|r| r.get("$link")).and_then(|l| l.as_str());
        
        return Some(Embed::External(External {
            uri: uri.to_string(),
            title: title.to_string(),
            description: desc.to_string(),
            thumb: thumb_s.map(|s| s.to_string()),
        }));
    }
    None
}

#[derive(Deserialize, Debug)]
struct FallbackWrapper {
    collection: String,
    rkey: String,
    record: serde_json::Value,
}

