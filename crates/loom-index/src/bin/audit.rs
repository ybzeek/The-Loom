use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use loom_core::compression::DictionaryHelper;
use loom_core::lbf::RecordType;
use std::env;
use std::collections::HashMap;
use serde_json::Value; // Make sure explicit dependency if needed, but implied by previous tools use

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        anyhow::bail!("Usage: audit <loom_file>");
    }
    let path = PathBuf::from(&args[1]);
    
    println!("🔍 Auditing Loom Archive: {:?}", path);
    // Open File
    let mut file = File::open(&path)?;
    let mut content = Vec::new();
    file.read_to_end(&mut content)?;
    
    if content.len() < 16 {
        anyhow::bail!("File too short");
    }
    
    if &content[0..4] != b"LOOM" {
        anyhow::bail!("Invalid Magic Bytes");
    }
    
    let version = u16::from_be_bytes(content[4..6].try_into().unwrap());
    let dict_id = u32::from_be_bytes(content[6..10].try_into().unwrap());
    println!("ℹ️  Version: {}, Dictionary: {}", version, dict_id);
    
    // Load Dictionary
    let dict_helper = DictionaryHelper::new("dictionaries");
    let dict_data = dict_helper.load(dict_id)?;
    let mut decompressor = zstd::bulk::Decompressor::with_dictionary(&dict_data)?;
    
    // Stats
    let mut stats = vec![0u64; 256];
    let mut total_events = 0u64;
    let mut bad_blocks = 0u64;
    let mut fallback_counts: HashMap<String, u64> = HashMap::new();
    
    // Scan
    let mut cursor = 16;
    while cursor + 16 <= content.len() {
        let _block_time = u64::from_be_bytes(content[cursor..cursor+8].try_into().unwrap());
        cursor += 8;
        let _block_count = u32::from_be_bytes(content[cursor..cursor+4].try_into().unwrap());
        cursor += 4;
        let block_len = u32::from_be_bytes(content[cursor..cursor+4].try_into().unwrap()) as usize;
        cursor += 4;
        
        if cursor + block_len > content.len() {
            println!("❌ Truncated file at offset {}", cursor);
            break;
        }
        
        let compressed = &content[cursor..cursor+block_len];
        cursor += block_len;
        
        match decompressor.decompress(compressed, 10 * 1024 * 1024) {
            Ok(data) => {
                if let Err(e) = parse_block(&data, &mut stats, &mut total_events, &mut fallback_counts) {
                    println!("⚠️  Block Parse Error: {}", e);
                    bad_blocks += 1;
                }
            },
            Err(e) => {
                println!("❌ Decompression Failed: {}", e);
                bad_blocks += 1;
            }
        }
    }
    
    println!("\n📊 Audit Results:");
    println!("-----------------");
    println!("Total Events: {}", total_events);
    if bad_blocks > 0 {
        println!("Bad Blocks: {}", bad_blocks);
    }
    
    // Print Fallback Analysis
    if !fallback_counts.is_empty() {
        println!("\n📦 JSON Fallback Breakdown:");
        let mut sorted_fallbacks: Vec<_> = fallback_counts.iter().collect();
        sorted_fallbacks.sort_by(|a, b| b.1.cmp(a.1));
        for (key, count) in sorted_fallbacks {
            println!("   - {:<40}: {}", key, count);
        }
        println!("");
    }
    
    let types = [
        (0, "JSON (Fallback)"),
        (1, "Like"),
        (2, "Post"),
        (3, "Follow"),
        (4, "Repost"),
        (5, "Block"),
        (6, "Delete"),
        (7, "ThreadGate"),
        (8, "Profile"),
        (9, "PostGate"),
        (10, "ListItem"),
        (11, "FeedGenerator"),
        (12, "GraphListBlock"),
        (13, "ActorStatus"),
        (14, "ChatDecl")
    ];
    
    for (id, name) in types {
        if stats[id] > 0 {
            let pct = (stats[id] as f64 / total_events as f64) * 100.0;
            println!("Type {:<2} ({:<15}): {:<8} ({:.2}%)", id, name, stats[id], pct);
        }
    }
    
    // Unknowns
    let known_ids: Vec<usize> = types.iter().map(|(i, _)| *i).collect();
    for i in 0..256 {
        if stats[i] > 0 && !known_ids.contains(&i) {
             println!("⚠️  UNKNOWN TYPE {}: {}", i, stats[i]);
        }
    }

    Ok(())
}

fn parse_block(data: &[u8], stats: &mut Vec<u64>, total: &mut u64, fallback_counts: &mut HashMap<String, u64>) -> anyhow::Result<()> {
    let mut i = 0;
    while i < data.len() {
        let type_byte = data[i];
        i += 1;
        
        // Common Header: Author(4) + Time(8)
        if i + 12 > data.len() { return Err(anyhow::anyhow!("Truncated Header")); }
        i += 12;
        
        stats[type_byte as usize] += 1;
        println!("Record Type {} at offset {} (count={})", type_byte, i-13, stats[type_byte as usize]);
        *total += 1;
        
        match type_byte {
            0 => { // JSON
                if i + 4 > data.len() { return Err(anyhow::anyhow!("Truncated JSON Len")); }
                let len = u32::from_be_bytes(data[i..i+4].try_into().unwrap()) as usize;
                i += 4;
                if i + len > data.len() { return Err(anyhow::anyhow!("Truncated JSON Body")); }
                
                // Parse JSON to classify
                if let Ok(json_slice) = std::str::from_utf8(&data[i..i+len]) {
                    if let Ok(val) = serde_json::from_str::<Value>(json_slice) {
                         let collection = val.get("collection")
                            .and_then(|v| v.as_str())
                            .or_else(|| val.get("$type").and_then(|v| v.as_str()))
                            .unwrap_or("unknown_json");
                        *fallback_counts.entry(collection.to_string()).or_insert(0) += 1;

                        if collection == "app.bsky.actor.status" || 
                           collection == "chat.bsky.actor.declaration" || 
                           collection == "app.bsky.graph.listblock" || 
                           collection == "app.bsky.feed.generator" {
                            println!("FOUND SAMPLE for {}:\n{}\n", collection, json_slice);
                        }
                    }
                }

                // Inspect first few JSONs to debug
                if stats[0] <= 3 {
                    if let Ok(s) = std::str::from_utf8(&data[i..i+len]) {
                        println!("⚠️  Sample JSON Fallback: {}", s);
                    }
                }
                
                i += len;
            },
            1 | 4 => { // Like / Repost
                // [Target: 4]
                if i + 4 > data.len() { return Err(anyhow::anyhow!("Truncated Pointer Target")); }
                i += 4;
                // [CID Len: 2]
                if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Pointer CID Len")); }
                let clen = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                i += 2;
                if i + clen > data.len() { return Err(anyhow::anyhow!("Truncated Pointer CID")); }
                i += clen;
                // [Rkey Len: 2]
                if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Pointer Rkey Len")); }
                let rlen = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                i += 2;
                if i + rlen > data.len() { return Err(anyhow::anyhow!("Truncated Pointer Rkey")); }
                i += rlen;
            },
            2 => { // Post
                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Post Flags")); }
                let flags = data[i];
                i += 1;
                
                // Rkey(1+N)
                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Post RKey Len")); }
                let rlen = data[i] as usize;
                i += 1;
                if i + rlen > data.len() { return Err(anyhow::anyhow!("Truncated Post RKey")); }
                i += rlen;
                
                // Text(2+N)
                if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Post Text Len")); }
                let tlen = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                i += 2;
                if i + tlen > data.len() { return Err(anyhow::anyhow!("Truncated Post Text")); }
                i += tlen;
                
                // Flag 1: Reply
                if (flags & 0x01) != 0 {
                    if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Reply Root Len")); }
                    let r_len = data[i] as usize;
                    i += 1;
                    if i + r_len > data.len() { return Err(anyhow::anyhow!("Truncated Reply Root")); }
                    i += r_len;
                    
                    if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Reply Parent Len")); }
                    let p_len = data[i] as usize;
                    i += 1;
                    if i + p_len > data.len() { return Err(anyhow::anyhow!("Truncated Reply Parent")); }
                    i += p_len;
                }
                
                // Flag 2: Facets
                if (flags & 0x02) != 0 {
                    if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Facet Count")); }
                    let count = data[i] as usize;
                    i += 1;
                    for _ in 0..count {
                        if i + 5 > data.len() { return Err(anyhow::anyhow!("Truncated Facet Header")); }
                        i += 4; // Start/End
                        let ftype = data[i];
                        i += 1;
                        match ftype {
                            0 => { // Mention
                                if i + 4 > data.len() { return Err(anyhow::anyhow!("Truncated Mention ID")); }
                                i += 4;
                            },
                            1 => { // Link
                                if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Link Len")); }
                                let u_len = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                                i += 2;
                                if i + u_len > data.len() { return Err(anyhow::anyhow!("Truncated Link Body")); }
                                i += u_len;
                            },
                            2 => { // Tag
                                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Tag Len")); }
                                let t_len = data[i] as usize;
                                i += 1;
                                if i + t_len > data.len() { return Err(anyhow::anyhow!("Truncated Tag Body")); }
                                i += t_len;
                            },
                            _ => return Err(anyhow::anyhow!("Unknown Facet Type")),
                        }
                    }
                }
                
                // Flag 3: Embed (0x04)
                if (flags & 0x04) != 0 {
                    let mut cursor_mut = i;
                    skip_embed(data, &mut cursor_mut)?;
                    i = cursor_mut;
                }
                
                // Flag 4: Langs (0x08)
                if (flags & 0x08) != 0 {
                    if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Lang Count")); }
                    let c = data[i] as usize;
                    i += 1;
                    for _ in 0..c {
                        if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Lang Len")); }
                        let l = data[i] as usize;
                        i += 1;
                        if i + l > data.len() { return Err(anyhow::anyhow!("Truncated Lang Body")); }
                        i += l;
                    }
                }
                
                // Flag 5: Labels (0x10)
                if (flags & 0x10) != 0 {
                    if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Label Count")); }
                    let c = data[i] as usize;
                    i += 1;
                    for _ in 0..c {
                         if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Label Len")); }
                        let l = data[i] as usize;
                        i += 1;
                        if i + l > data.len() { return Err(anyhow::anyhow!("Truncated Label Body")); }
                        i += l;
                    }
                }
                
                 // Flag 6: Tags (0x20)
                if (flags & 0x20) != 0 {
                    if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Tag Count")); }
                    let c = data[i] as usize;
                    i += 1;
                    for _ in 0..c {
                        if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Tag Len")); }
                        let l = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                        i += 2;
                        if i + l > data.len() { return Err(anyhow::anyhow!("Truncated Tag Body")); }
                        i += l;
                    }
                }
            },
            3 | 5 => { // Follow / Block
                if i + 4 > data.len() { return Err(anyhow::anyhow!("Truncated Graph Target")); }
                i += 4;
            },
            6 => { // Delete
                if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Delete ColID/Rlen")); }
                i += 1; // Col
                let len = data[i] as usize;
                i += 1;
                if i + len > data.len() { return Err(anyhow::anyhow!("Truncated Delete Rkey")); }
                i += len;
            },
            7 => { // ThreadGate
                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated TG RLen")); }
                let len = data[i] as usize;
                i += 1;
                if i + len > data.len() { return Err(anyhow::anyhow!("Truncated TG Rkey")); }
                i += len;
            },
            8 => { // Profile
                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Profile Flags")); }
                let flags = data[i];
                i += 1;
                
                // Display Name
                if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Prof DN Len")); }
                let l = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                i += 2 + l;
                // Desc
                 if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Prof Desc Len")); }
                let l = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                i += 2 + l;
                // Avatar
                 if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Prof Ava Len")); }
                let l = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                i += 2 + l;
                // Banner
                 if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Prof Ban Len")); }
                let l = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                i += 2 + l;
                
                // Labels (0x01)
                if (flags & 0x01) != 0 {
                    if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Prof Lbl Count")); }
                    let c = data[i] as usize;
                    i += 1;
                     for _ in 0..c {
                        if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Prof Lbl Len")); }
                        let l = data[i] as usize;
                        i += 1;
                        if i + l > data.len() { return Err(anyhow::anyhow!("Truncated Prof Lbl Body")); }
                        i += l;
                    }
                }
                // JoinedVia (0x02)
                if (flags & 0x02) != 0 {
                    if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Prof JV Len")); }
                    let l = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                    i += 2 + l;
                }
                // CreatedAt (0x04)
                if (flags & 0x04) != 0 {
                    if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Prof CA Len")); }
                    let l = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                    i += 2 + l;
                }
            },
            9 => { // PostGate
                if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated PG URI Len")); }
                let l = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                i += 2 + l;
                
                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated PG Detached Count")); }
                let c = data[i] as usize;
                i += 1;
                 for _ in 0..c {
                    if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated PG Detached Len")); }
                    let l = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                    i += 2 + l;
                 }
            }, 
            10 => { // ListItem
                if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated List URI Len")); }
                let l = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize;
                i += 2 + l;
                
                if i + 4 > data.len() { return Err(anyhow::anyhow!("Truncated List Subject")); }
                i += 4;
                
                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated List Rkey Len")); }
                let l = data[i] as usize;
                i += 1 + l;
            },
            11 => { // FeedGenerator
                // RKey
                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Gen RKey Len")); }
                let len = data[i] as usize; i += 1;
                if i + len > data.len() { return Err(anyhow::anyhow!("Truncated Gen RKey")); }
                i += len;
                // DID
                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Gen DID Len")); }
                let len = data[i] as usize; i += 1;
                if i + len > data.len() { return Err(anyhow::anyhow!("Truncated Gen DID")); }
                i += len;
                // Name
                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Gen Name Len")); }
                let len = data[i] as usize; i += 1;
                if i + len > data.len() { return Err(anyhow::anyhow!("Truncated Gen Name")); }
                i += len;
                // Desc (u16)
                if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Gen Desc Len")); }
                let len = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize; i += 2;
                if i + len > data.len() { return Err(anyhow::anyhow!("Truncated Gen Desc")); }
                i += len;
                // Avatar
                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Gen Avatar Flag")); }
                let has = data[i]; i += 1;
                if has == 1 {
                    if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Gen Avatar Len")); }
                    let len = data[i] as usize; i += 1;
                    if i + len > data.len() { return Err(anyhow::anyhow!("Truncated Gen Avatar")); }
                    i += len;
                }
                // Created (u8 len)
                if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Gen Created Len")); }
                let len = data[i] as usize; i += 1;
                if i + len > data.len() { return Err(anyhow::anyhow!("Truncated Gen Created")); }
                i += len;
            },
            12 => { // GraphListBlock
                 if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated LB RKey Len")); }
                 let len = data[i] as usize; i += 1;
                 if i + len > data.len() { return Err(anyhow::anyhow!("Truncated LB RKey")); }
                 i += len;
                 
                 if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated LB Subj Len")); }
                 let len = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize; i += 2;
                 if i + len > data.len() { return Err(anyhow::anyhow!("Truncated LB Subj")); }
                 i += len;
            },
            13 => { // ActorStatus
                 if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Status RKey Len")); }
                 let rlen = data[i] as usize; i += 1;
                 if i + rlen > data.len() { return Err(anyhow::anyhow!("Truncated Status RKey")); }
                 let rkey = std::str::from_utf8(&data[i..i+rlen]).unwrap_or("BAD_UTF8");
                 i += rlen;
                 
                 // Status (u16 len)
                 if i + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Status Text Len")); }
                 let slen = u16::from_be_bytes(data[i..i+2].try_into().unwrap()) as usize; i += 2;
                 if i + slen > data.len() { return Err(anyhow::anyhow!("Truncated Status Text")); }
                 // let status = std::str::from_utf8(&data[i..i+slen]).unwrap_or("BAD_UTF8");
                 i += slen;
                 
                 if i + 4 > data.len() { return Err(anyhow::anyhow!("Truncated Status Duration")); }
                 let dur = i32::from_be_bytes(data[i..i+4].try_into().unwrap());
                 i += 4;
                 
                 if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Status Embed Flag")); }
                 let embed_type = data[i];
                 
                 println!("DEBUG: Read ActorStatus offset={} rkey={} slen={} dur={} embed={}", i, rkey, slen, dur, embed_type);

                 if embed_type != 0 {
                    let mut cursor_mut = i;
                    skip_embed(data, &mut cursor_mut)?;
                    i = cursor_mut;
                 } else {
                    i += 1;
                 }
            },
            14 => { // ChatDeclaration
                 if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Chat RKey Len")); }
                 let len = data[i] as usize; i += 1;
                 if i + len > data.len() { return Err(anyhow::anyhow!("Truncated Chat RKey")); }
                 i += len;
                 if i + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Chat Mode")); }
                 i += 1;
            },
            _ => return Err(anyhow::anyhow!("Unknown Record Type: {}", type_byte)),
        }
    }
    Ok(())
}

fn skip_embed(data: &[u8], cursor: &mut usize) -> anyhow::Result<()> {
    if *cursor + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Embed Type")); }
    let etype = data[*cursor];
    *cursor += 1;
    
    match etype {
        1 => { // Quote
           *cursor += 5; // Target(4) + Col(1)
           if *cursor + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Quote CID Len")); }
           let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
           *cursor += 2 + l;
           if *cursor + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Quote Rkey Len")); }
           let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
           *cursor += 2 + l;
        },
        2 => { // Images
           if *cursor + 1 > data.len() { return Err(anyhow::anyhow!("Truncated Img Count")); }
           let c = data[*cursor] as usize;
           *cursor += 1;
           for _ in 0..c {
               if *cursor + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Img Alt")); }
               let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
               *cursor += 2 + l;
               if *cursor + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Img Link")); }
               let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
               *cursor += 2 + l;
               *cursor += 4; // Aspect
           }
        },
        3 => { // External
            if *cursor + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Ext URI")); }
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
            let ulen = l;
            *cursor += 2 + l;
            if *cursor + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Ext Title")); }
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
            let tlen = l;
            *cursor += 2 + l;
            if *cursor + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Ext Desc")); }
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
            let dlen = l;
            *cursor += 2 + l;
             if *cursor + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Ext Thumb")); }
            let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
            let thlen = l;
            *cursor += 2 + l;
            println!("DEBUG: External Embed u={} t={} d={} th={}", ulen, tlen, dlen, thlen);
        },
        4 => { // RecordWithMedia
            // Recurse Left
            skip_embed(data, cursor)?;
            // Recurse Right
            skip_embed(data, cursor)?;
        },
        5 => { // Video
           if *cursor + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Vid Link")); }
           let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
           *cursor += 2 + l;
           *cursor += 4; // Aspect
           if *cursor + 2 > data.len() { return Err(anyhow::anyhow!("Truncated Vid Alt")); }
           let l = u16::from_be_bytes(data[*cursor..*cursor+2].try_into().unwrap()) as usize;
           *cursor += 2 + l;
        },
        _ => return Err(anyhow::anyhow!("Unknown Embed Type")),
    }
    Ok(())
}

