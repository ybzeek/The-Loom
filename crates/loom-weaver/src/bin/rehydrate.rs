use anyhow::Result;
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Read, BufWriter, Write, Seek, SeekFrom};
use std::path::PathBuf;
use serde_json::json;
use loom_core::archive::{LoomHeader, LoomFooter, IdentityTable, LOOM_VERSION_V5};

/// The Loom Rehydrator: Inflate binary archives back to JSON Firehose
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// The .loom file to rehydrate
    #[arg(short, long)]
    file: PathBuf,

    /// Output JSONL file (defaults to stdout if not specified)
    #[arg(short, long)]
    output: Option<PathBuf>,
}

/// Wrapper that can resolve DIDs from either embedded table or external dictionary
struct DIDResolver {
    embedded_table: Option<IdentityTable>,
    external_dict: Option<loom_core::dictionary::IdentityDictionary>,
}

impl DIDResolver {
    fn lookup_did(&self, id: u32) -> Option<String> {
        // Try embedded table first (v5)
        if let Some(table) = &self.embedded_table {
            if let Some(did) = table.get_did(id) {
                return Some(did.to_string());
            }
        }
        // Fall back to external dictionary (v4 compat)
        if let Some(dict) = &self.external_dict {
            return dict.lookup_did(id);
        }
        None
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    
    // Open input file
    let path = args.file;
    if !path.exists() {
        anyhow::bail!("File not found: {:?}", path);
    }
    let file = File::open(&path)?;
    let mut reader = BufReader::new(file);
    
    // Parse header to detect version
    let header = LoomHeader::read(&mut reader)?;
    eprintln!("Archive version: {}", header.version);
    
    // Setup DID resolver based on archive version
    let resolver = if header.version >= LOOM_VERSION_V5 && header.has_identity_table() {
        // v5: Read embedded identity table from end of file
        eprintln!("Reading embedded identity table (self-contained archive)...");
        
        // Read footer from end of file
        reader.seek(SeekFrom::End(-(LoomFooter::SIZE as i64)))?;
        let footer = LoomFooter::read(&mut reader)?;
        
        if footer.identity_table_offset == 0 {
            anyhow::bail!("Archive has identity table flag but offset is 0");
        }
        
        // Read compressed identity table
        reader.seek(SeekFrom::Start(footer.identity_table_offset))?;
        let mut compressed = vec![0u8; footer.identity_table_len as usize];
        reader.read_exact(&mut compressed)?;
        
        // Verify checksum
        let actual_crc = loom_core::archive::crc32(&compressed);
        if actual_crc != footer.checksum {
            anyhow::bail!("Identity table checksum mismatch: expected {:08x}, got {:08x}", 
                         footer.checksum, actual_crc);
        }
        
        let table = IdentityTable::decompress(&compressed)?;
        eprintln!("Loaded {} identities from embedded table", table.len());
        
        // Seek back to start of shuttles
        reader.seek(SeekFrom::Start(16))?;
        
        DIDResolver {
            embedded_table: Some(table),
            external_dict: None,
        }
    } else {
        // v4 or earlier: Use external identity.fst
        eprintln!("Legacy archive (v{}), loading external identity.fst...", header.version);
        let mut dict = loom_core::dictionary::IdentityDictionary::new();
        if std::path::Path::new("identity.fst").exists() {
            dict.load_archive("identity.fst")?;
            eprintln!("Building Reverse Index for rehydration...");
            dict.build_reverse_cache()?;
            eprintln!("Reverse Index Built.");
        } else {
            eprintln!("WARNING: No identity.fst found! DIDs will show as UNKNOWN_ID:N");
        }
        
        DIDResolver {
            embedded_table: None,
            external_dict: Some(dict),
        }
    };

    // Load ZSTD Dictionary
    let zstd_dict_data = std::fs::read("zstd_dictionary").unwrap_or_default();
    
    // Setup Output
    let mut writer: Box<dyn Write> = if let Some(out_path) = args.output {
        Box::new(BufWriter::new(File::create(out_path)?))
    } else {
        Box::new(std::io::stdout())
    };

    // Calculate shuttles end position (for v5, stop before identity table)
    let shuttles_end = if header.version >= LOOM_VERSION_V5 && header.has_identity_table() {
        reader.seek(SeekFrom::End(-(LoomFooter::SIZE as i64)))?;
        let footer = LoomFooter::read(&mut reader)?;
        reader.seek(SeekFrom::Start(16))?;
        Some(footer.identity_table_offset)
    } else {
        None
    };

    let mut count = 0;

    // Read Blocks
    loop {
        // Check if we've reached the identity table (v5)
        if let Some(end_pos) = shuttles_end {
            let current_pos = reader.stream_position()?;
            if current_pos >= end_pos {
                break;
            }
        }
        
        // [Timestamp u64] [LoomID u32] [Length u32] [Payload...]
        let mut ts_bytes = [0u8; 8];
        if reader.read_exact(&mut ts_bytes).is_err() { break; }
        
        // Skip ID (4)
        let mut id_bytes = [0u8; 4];
        reader.read_exact(&mut id_bytes)?;
        let _batch_id = u32::from_be_bytes(id_bytes);
        
        let mut len_bytes = [0u8; 4];
        reader.read_exact(&mut len_bytes)?;
        let len = u32::from_be_bytes(len_bytes) as usize;
        
        let mut payload = vec![0u8; len];
        reader.read_exact(&mut payload)?;
        
        // Decompress
        let mut decoder = zstd::stream::Decoder::with_dictionary(std::io::Cursor::new(&payload), &zstd_dict_data)?;
        let mut decompressed = Vec::new();
        decoder.read_to_end(&mut decompressed)?;
        
        // 7. Parse Records
        let mut cursor = std::io::Cursor::new(decompressed);
        while cursor.position() < cursor.get_ref().len() as u64 {
            let mut type_byte = [0u8; 1];
            if cursor.read_exact(&mut type_byte).is_err() { break; }
            
            // Debug failure context
            // eprintln!("Type: {}", type_byte[0]);

            
            // Common Header
            let mut auth_bytes = [0u8; 4];
            cursor.read_exact(&mut auth_bytes)?;
            let auth_id = u32::from_be_bytes(auth_bytes);
            
            let mut time_bytes = [0u8; 8];
            cursor.read_exact(&mut time_bytes)?;
            let time_us = u64::from_be_bytes(time_bytes);
            let time_str = chrono::DateTime::from_timestamp(time_us as i64 / 1_000_000, (time_us % 1_000_000 * 1000) as u32)
                .unwrap_or_default()
                .to_rfc3339();

            // Resolve Author
            let author_did = resolver.lookup_did(auth_id).unwrap_or_else(|| format!("UNKNOWN_ID:{}", auth_id));
             
            let event = match type_byte[0] {
                1 | 4 => { // Like | Repost
                    // [TargetID: 4][CID Len: 2][CID: N][Rkey Len: 2][Rkey: N]
                    let mut target_b = [0u8; 4];
                    cursor.read_exact(&mut target_b)?;
                    let target_id = u32::from_be_bytes(target_b);
                    let target_did = resolver.lookup_did(target_id).unwrap_or_else(|| format!("UNKNOWN_ID:{}", target_id));

                    let mut cid_len_b = [0u8; 2];
                    cursor.read_exact(&mut cid_len_b)?;
                    let mut cid = vec![0u8; u16::from_be_bytes(cid_len_b) as usize];
                    cursor.read_exact(&mut cid)?;
                    
                    let mut rkey_len_b = [0u8; 2];
                    cursor.read_exact(&mut rkey_len_b)?;
                    let mut rkey = vec![0u8; u16::from_be_bytes(rkey_len_b) as usize];
                    cursor.read_exact(&mut rkey)?;
                    
                    let collection = if type_byte[0] == 1 { "app.bsky.feed.like" } else { "app.bsky.feed.repost" };
                    let subject_uri = format!("at://{}/app.bsky.feed.post/{}", target_did, String::from_utf8_lossy(&rkey));

                    json!({
                        "did": author_did,
                        "time_us": time_us,
                        "kind": "commit",
                        "commit": {
                            "collection": collection,
                            "operation": "create",
                            "record": {
                                "subject": {
                                    "cid": String::from_utf8_lossy(&cid),
                                    "uri": subject_uri
                                },
                                "createdAt": time_str
                            }
                        }
                    })
                },
                3 | 5 => { // Follow | Block
                    // [TargetID: 4]
                    let mut target_b = [0u8; 4];
                    cursor.read_exact(&mut target_b)?;
                    let target_id = u32::from_be_bytes(target_b);
                    let target_did = resolver.lookup_did(target_id).unwrap_or_else(|| format!("UNKNOWN_ID:{}", target_id));
                    
                    let collection = if type_byte[0] == 3 { "app.bsky.graph.follow" } else { "app.bsky.graph.block" };
                    
                    json!({
                        "did": author_did,
                        "time_us": time_us,
                        "kind": "commit",
                        "commit": {
                            "collection": collection,
                            "operation": "create",
                            "record": {
                                "subject": target_did,
                                "createdAt": time_str
                            }
                        }
                    })
                },
                2 => { // Post
                    // [Flags: 1] [RkeyLen: 1] [Rkey...] [TextLen: 2] [Text...]
                    let mut flags = [0u8; 1];
                    cursor.read_exact(&mut flags)?;
                    
                    let mut rkey_len_b = [0u8; 1];
                    cursor.read_exact(&mut rkey_len_b)?;
                    let mut post_rkey = vec![0u8; rkey_len_b[0] as usize];
                    cursor.read_exact(&mut post_rkey)?;
                    
                    let mut text_len_b = [0u8; 2];
                    cursor.read_exact(&mut text_len_b)?;
                    let mut text_bytes = vec![0u8; u16::from_be_bytes(text_len_b) as usize];
                    cursor.read_exact(&mut text_bytes)?;
                    
                    let mut reply_json = serde_json::Value::Null;
                    if (flags[0] & 0x01) != 0 {
                        // Has Reply
                        let mut r_len_b = [0u8; 1];
                        cursor.read_exact(&mut r_len_b)?;
                        let mut root_b = vec![0u8; r_len_b[0] as usize];
                        cursor.read_exact(&mut root_b)?;
                        
                        let mut p_len_b = [0u8; 1];
                        cursor.read_exact(&mut p_len_b)?;
                        let mut parent_b = vec![0u8; p_len_b[0] as usize];
                        cursor.read_exact(&mut parent_b)?;

                         reply_json = json!({
                            "root": { "cid": String::from_utf8_lossy(&root_b), "uri": "" },
                            "parent": { "cid": String::from_utf8_lossy(&parent_b), "uri": "" }
                        });
                    }

                    let mut record_json = json!({
                        "text": String::from_utf8_lossy(&text_bytes),
                        "reply": reply_json,
                        "createdAt": time_str,
                        "$type": "app.bsky.feed.post"
                    });

                    // Handle Facets (Flag 0x02)
                    if (flags[0] & 0x02) != 0 {
                        let mut count_b = [0u8; 1];
                        cursor.read_exact(&mut count_b)?;
                        let f_count = count_b[0] as usize;
                        let mut facets_map: std::collections::BTreeMap<(i64, i64), Vec<serde_json::Value>> = std::collections::BTreeMap::new();
                        
                        for _ in 0..f_count {
                            let mut start_b = [0u8; 2]; cursor.read_exact(&mut start_b)?;
                            let mut end_b = [0u8; 2]; cursor.read_exact(&mut end_b)?;
                            let start = u16::from_be_bytes(start_b) as i64;
                            let end = u16::from_be_bytes(end_b) as i64;
                            
                            let mut type_b = [0u8; 1]; cursor.read_exact(&mut type_b)?;
                            let feat = match type_b[0] {
                                0 => { // Mention
                                    let mut did_b = [0u8; 4]; cursor.read_exact(&mut did_b)?;
                                    let d_id = u32::from_be_bytes(did_b);
                                    let d_str = resolver.lookup_did(d_id).unwrap_or_else(|| format!("UNKNOWN:{}", d_id));
                                    json!({"$type": "app.bsky.richtext.facet#mention", "did": d_str})
                                },
                                1 => { // Link
                                    let mut l_b = [0u8; 2]; cursor.read_exact(&mut l_b)?;
                                    let mut uri = vec![0u8; u16::from_be_bytes(l_b) as usize];
                                    cursor.read_exact(&mut uri)?;
                                    json!({"$type": "app.bsky.richtext.facet#link", "uri": String::from_utf8_lossy(&uri)})
                                },
                                2 => { // Tag
                                    let mut l_b = [0u8; 1]; cursor.read_exact(&mut l_b)?;
                                    let mut tag = vec![0u8; l_b[0] as usize];
                                    cursor.read_exact(&mut tag)?;
                                    json!({"$type": "app.bsky.richtext.facet#tag", "tag": String::from_utf8_lossy(&tag)})
                                },
                                _ => json!({})
                            };
                            facets_map.entry((start, end)).or_insert_with(Vec::new).push(feat);
                        }

                        let mut facets_arr = Vec::new();
                        for ((s, e), feats) in facets_map {
                            facets_arr.push(json!({
                                "index": { "byteStart": s, "byteEnd": e },
                                "features": feats
                            }));
                        }
                        
                        if let Some(obj) = record_json.as_object_mut() {
                            obj.insert("facets".to_string(), json!(facets_arr));
                        }
                    }

                    // Handle Embeds (Flag 0x04) - LBF v5
                    if (flags[0] & 0x04) != 0 {
                         if let Ok(emb_json) = unpack_embed(&mut cursor, &resolver) {
                             if let Some(obj) = record_json.as_object_mut() {
                                 obj.insert("embed".to_string(), emb_json);
                             }
                         }
                    }

                    // Handle Langs (Flag 0x08)
                    if (flags[0] & 0x08) != 0 {
                        let mut count_b = [0u8; 1]; cursor.read_exact(&mut count_b)?;
                        let l_count = count_b[0] as usize;
                        let mut langs_arr = Vec::new();
                        for _ in 0..l_count {
                            let mut l_len = [0u8; 1]; cursor.read_exact(&mut l_len)?;
                            let mut lang = vec![0u8; l_len[0] as usize];
                            cursor.read_exact(&mut lang)?;
                            langs_arr.push(String::from_utf8_lossy(&lang).to_string());
                        }
                        if let Some(obj) = record_json.as_object_mut() {
                            obj.insert("langs".to_string(), json!(langs_arr));
                        }
                    }

                    // Handle Labels (Flag 0x10)
                    if (flags[0] & 0x10) != 0 {
                        let mut count_b = [0u8; 1]; cursor.read_exact(&mut count_b)?;
                        let l_count = count_b[0] as usize;
                        let mut labels_arr = Vec::new();
                        for _ in 0..l_count {
                            let mut l_len = [0u8; 1]; cursor.read_exact(&mut l_len)?;
                            let mut label = vec![0u8; l_len[0] as usize];
                            cursor.read_exact(&mut label)?;
                            labels_arr.push(json!({"val": String::from_utf8_lossy(&label)}));
                        }
                        if let Some(obj) = record_json.as_object_mut() {
                            obj.insert("labels".to_string(), json!({"values": labels_arr}));
                        }
                    }

                    // Handle Tags (Flag 0x20)
                    if (flags[0] & 0x20) != 0 {
                        let mut count_b = [0u8; 1]; cursor.read_exact(&mut count_b)?;
                        let t_count = count_b[0] as usize;
                        let mut tags_arr = Vec::new();
                        for _ in 0..t_count {
                            let mut t_len = [0u8; 2]; cursor.read_exact(&mut t_len)?;
                            let mut tag = vec![0u8; u16::from_be_bytes(t_len) as usize];
                            cursor.read_exact(&mut tag)?;
                            tags_arr.push(String::from_utf8_lossy(&tag).to_string());
                        }
                        if let Some(obj) = record_json.as_object_mut() {
                            obj.insert("tags".to_string(), json!(tags_arr));
                        }
                    }

                    json!({
                        "did": author_did,
                        "time_us": time_us,
                        "kind": "commit",
                        "commit": {
                            "collection": "app.bsky.feed.post",
                            "operation": "create",
                            "rkey": String::from_utf8_lossy(&post_rkey),
                            "record": record_json
                        }
                    })
                },
                6 => { // Delete
                    // [Collection: 1] [RkeyLen: 1] [Rkey: N]
                    let mut col_b = [0u8; 1]; cursor.read_exact(&mut col_b)?;
                    let collection = match col_b[0] {
                        1 => "app.bsky.feed.like",
                        2 => "app.bsky.feed.post",
                        3 => "app.bsky.graph.follow",
                        4 => "app.bsky.feed.repost",
                        5 => "app.bsky.graph.block",
                        6 => "app.bsky.graph.list",
                        7 => "app.bsky.graph.listitem",
                        8 => "app.bsky.actor.profile",
                        9 => "app.bsky.feed.threadgate",
                        10 => "app.bsky.graph.listblock",
                        _ => "unknown"
                    };
                    
                    let mut rkey_len = [0u8; 1]; cursor.read_exact(&mut rkey_len)?;
                    let mut rkey = vec![0u8; rkey_len[0] as usize];
                    cursor.read_exact(&mut rkey)?;
                    
                    json!({
                        "did": author_did,
                        "time_us": time_us,
                        "kind": "commit",
                        "commit": {
                            "collection": collection,
                            "operation": "delete",
                            "rkey": String::from_utf8_lossy(&rkey)
                        }
                    })
                },
                7 => { // ThreadGate
                     // [RkeyLen: 1] [Rkey: N]
                     let mut rkey_len = [0u8; 1]; cursor.read_exact(&mut rkey_len)?;
                     let mut rkey = vec![0u8; rkey_len[0] as usize];
                     cursor.read_exact(&mut rkey)?;
                     
                     let post_uri = format!("at://{}/app.bsky.feed.post/{}", author_did, String::from_utf8_lossy(&rkey));
                     
                     json!({
                        "did": author_did,
                        "time_us": time_us,
                        "kind": "commit",
                        "commit": {
                            "collection": "app.bsky.feed.threadgate",
                            "operation": "create",
                            "rkey": String::from_utf8_lossy(&rkey),
                            "record": {
                                "$type": "app.bsky.feed.threadgate",
                                "createdAt": time_str,
                                "post": post_uri
                            }
                        }
                    })
                },
                13 => { // ActorStatus
                     // [RkeyLen: 1] [Rkey: N]
                     let mut rkey_len = [0u8; 1]; cursor.read_exact(&mut rkey_len)?;
                     let mut rkey = vec![0u8; rkey_len[0] as usize];
                     cursor.read_exact(&mut rkey)?;
                     
                     // [StatusLen: 2] [Status: N]
                     let mut slen_b = [0u8; 2]; cursor.read_exact(&mut slen_b)?;
                     let slen = u16::from_be_bytes(slen_b) as usize;
                     let mut status = vec![0u8; slen];
                     cursor.read_exact(&mut status)?;
                     
                     // [Duration: 4]
                     let mut dur_b = [0u8; 4]; cursor.read_exact(&mut dur_b)?;
                     let dur = i32::from_be_bytes(dur_b);
                     
                     // [EmbedFlag: 1]
                     let mut eflag = [0u8; 1]; cursor.read_exact(&mut eflag)?;
                     
                     let mut record = json!({
                         "$type": "app.bsky.actor.status",
                         "createdAt": time_str,
                         "status": String::from_utf8_lossy(&status)
                     });
                     
                     if dur > 0 {
                         if let Some(obj) = record.as_object_mut() {
                             obj.insert("durationMinutes".to_string(), json!(dur));
                         }
                     }
                     
                     if eflag[0] != 0 {
                          // Unpack Embed (Assume logic is shared or we need to respect header)
                          // lbf::encode_embed emits [Type][Data]
                          // So we can use unpack_embed, but we need to push the type byte back?
                          // unpack_embed reads type byte first.
                          // But here we already read eflag which IS the type byte or 0 if none.
                          // Actually checked lbf.rs:
                          // if let Some(e) = embed { encode_embed(...) } else { buf.push(0); }
                          // encode_embed pushes ID then body.
                          // So eflag IS the Type ID.
                          
                          // We need to inject it back or handle it.
                          // Let's modify unpack_embed to take the type we just read?
                          // Or reconstruct a reader.
                          // Easier to create a helper that takes type.

                          if let Ok(emb_json) = unpack_embed_with_type(eflag[0], &mut cursor, &resolver) {
                              if let Some(obj) = record.as_object_mut() {
                                  obj.insert("embed".to_string(), emb_json);
                              }
                          }
                     }

                     json!({
                        "did": author_did,
                        "time_us": time_us,
                        "kind": "commit",
                        "commit": {
                            "collection": "app.bsky.actor.status",
                            "operation": "create",
                            "rkey": String::from_utf8_lossy(&rkey),
                            "record": record
                        }
                    })
                },
                14 => { // ChatDeclaration
                     // [RkeyLen: 1] [Rkey: N]
                     let mut rkey_len = [0u8; 1]; cursor.read_exact(&mut rkey_len)?;
                     let mut rkey = vec![0u8; rkey_len[0] as usize];
                     cursor.read_exact(&mut rkey)?;
                     
                     // [AllowIncoming: 1] (1=all, 2=following, 3=none) - From lbf.rs
                     let mut p_b = [0u8; 1]; cursor.read_exact(&mut p_b)?;
                     let policy = match p_b[0] {
                         1 => "all",
                         2 => "following",
                         3 => "none",
                         _ => "all"
                     };
                     
                     json!({
                        "did": author_did,
                        "time_us": time_us,
                        "kind": "commit",
                        "commit": {
                            "collection": "chat.bsky.actor.declaration",
                            "operation": "create",
                            "rkey": String::from_utf8_lossy(&rkey),
                            "record": {
                                "$type": "chat.bsky.actor.declaration",
                                "allowIncoming": policy
                            }
                        }
                    })
                },
                8 => { // Profile
                    let mut flags = [0u8; 1]; cursor.read_exact(&mut flags)?;
                    
                    let mut d_len = [0u8; 2]; cursor.read_exact(&mut d_len)?;
                    let mut dn = vec![0u8; u16::from_be_bytes(d_len) as usize];
                    cursor.read_exact(&mut dn)?;

                    let mut desc_len = [0u8; 2]; cursor.read_exact(&mut desc_len)?;
                    let mut desc = vec![0u8; u16::from_be_bytes(desc_len) as usize];
                    cursor.read_exact(&mut desc)?;

                    let mut av_len = [0u8; 2]; cursor.read_exact(&mut av_len)?;
                    let mut av = vec![0u8; u16::from_be_bytes(av_len) as usize];
                    cursor.read_exact(&mut av)?;

                    let mut ban_len = [0u8; 2]; cursor.read_exact(&mut ban_len)?;
                    let mut ban = vec![0u8; u16::from_be_bytes(ban_len) as usize];
                    cursor.read_exact(&mut ban)?;

                    let mut record = json!({
                        "$type": "app.bsky.actor.profile",
                        "displayName": String::from_utf8_lossy(&dn),
                        "description": String::from_utf8_lossy(&desc)
                    });
                    
                    if !av.is_empty() { if let Some(obj) = record.as_object_mut() { obj.insert("avatar".to_string(), json!({ "ref": { "$link": String::from_utf8_lossy(&av) } })); } }
                    if !ban.is_empty() { if let Some(obj) = record.as_object_mut() { obj.insert("banner".to_string(), json!({ "ref": { "$link": String::from_utf8_lossy(&ban) } })); } }

                    if (flags[0] & 0x01) != 0 {
                          let mut count = [0u8; 1]; cursor.read_exact(&mut count)?;
                          let c = count[0] as usize;
                          for _ in 0..c {
                              let mut l_len = [0u8; 1]; cursor.read_exact(&mut l_len)?;
                              let mut l_d = vec![0u8; l_len[0] as usize];
                              cursor.read_exact(&mut l_d)?;
                          }
                    }
                    if (flags[0] & 0x02) != 0 {
                         let mut j_len = [0u8; 2]; cursor.read_exact(&mut j_len)?;
                         let mut j_d = vec![0u8; u16::from_be_bytes(j_len) as usize];
                         cursor.read_exact(&mut j_d)?;
                    }
                    if (flags[0] & 0x04) != 0 {
                         let mut c_len = [0u8; 2]; cursor.read_exact(&mut c_len)?;
                         let mut c_d = vec![0u8; u16::from_be_bytes(c_len) as usize];
                         cursor.read_exact(&mut c_d)?;
                         if let Some(obj) = record.as_object_mut() { obj.insert("createdAt".to_string(), json!(String::from_utf8_lossy(&c_d))); }
                    }

                     json!({ "did": author_did, "time_us": time_us, "kind": "commit", "commit": { "collection": "app.bsky.actor.profile", "operation": "update", "record": record } })
                },
                9 => { // PostGate
                     let mut u_len = [0u8; 2]; cursor.read_exact(&mut u_len)?;
                     let mut uri = vec![0u8; u16::from_be_bytes(u_len) as usize];
                     cursor.read_exact(&mut uri)?;
                     let mut c = [0u8; 1]; cursor.read_exact(&mut c)?;
                     let count = c[0] as usize;
                     for _ in 0..count {
                         let mut d_len = [0u8; 2]; cursor.read_exact(&mut d_len)?;
                         let mut d = vec![0u8; u16::from_be_bytes(d_len) as usize];
                         cursor.read_exact(&mut d)?;
                     }
                     json!({
                        "did": author_did,
                        "time_us": time_us,
                        "kind": "commit",
                        "commit": {
                            "collection": "app.bsky.feed.postgate",
                            "operation": "create",
                            "record": { "$type": "app.bsky.feed.postgate", "post": String::from_utf8_lossy(&uri) }
                        }
                    })
                },
                10 => { // ListItem
                    let mut l_len = [0u8; 2]; cursor.read_exact(&mut l_len)?;
                    let mut l_uri = vec![0u8; u16::from_be_bytes(l_len) as usize];
                    cursor.read_exact(&mut l_uri)?;
                    let mut s_b = [0u8; 4]; cursor.read_exact(&mut s_b)?;
                    let mut r_len = [0u8; 1]; cursor.read_exact(&mut r_len)?;
                    let mut rkey = vec![0u8; r_len[0] as usize];
                    cursor.read_exact(&mut rkey)?;

                    json!({
                        "did": author_did,
                        "time_us": time_us,
                        "kind": "commit",
                        "commit": {
                            "collection": "app.bsky.graph.listitem",
                            "operation": "create",
                            "rkey": String::from_utf8_lossy(&rkey),
                            "record": { "$type": "app.bsky.graph.listitem", "list": String::from_utf8_lossy(&l_uri) }
                        }
                    })
                },
                11 => { // FeedGenerator
                    let mut r_len = [0u8; 1]; cursor.read_exact(&mut r_len)?;
                    let mut rkey = vec![0u8; r_len[0] as usize];
                    cursor.read_exact(&mut rkey)?;
                    let mut d_len = [0u8; 1]; cursor.read_exact(&mut d_len)?;
                    let mut did = vec![0u8; d_len[0] as usize];
                    cursor.read_exact(&mut did)?;
                    let mut n_len = [0u8; 1]; cursor.read_exact(&mut n_len)?;
                    let mut name = vec![0u8; n_len[0] as usize];
                    cursor.read_exact(&mut name)?;
                    let mut ds_len = [0u8; 2]; cursor.read_exact(&mut ds_len)?;
                    let mut desc = vec![0u8; u16::from_be_bytes(ds_len) as usize];
                    cursor.read_exact(&mut desc)?;
                    let mut f = [0u8; 1]; cursor.read_exact(&mut f)?;
                    if f[0] == 1 {
                         let mut a_len = [0u8; 1]; cursor.read_exact(&mut a_len)?;
                         let mut av = vec![0u8; a_len[0] as usize];
                         cursor.read_exact(&mut av)?;
                    }
                    let mut c_len = [0u8; 1]; cursor.read_exact(&mut c_len)?;
                    let mut c = vec![0u8; c_len[0] as usize];
                    cursor.read_exact(&mut c)?;
                    
                    json!({
                        "did": author_did,
                        "time_us": time_us,
                        "kind": "commit",
                        "commit": {
                            "collection": "app.bsky.feed.generator",
                            "operation": "create",
                            "rkey": String::from_utf8_lossy(&rkey),
                            "record": { "$type": "app.bsky.feed.generator", "displayName": String::from_utf8_lossy(&name) }
                        }
                    })
                },
                12 => { // GraphListBlock
                    let mut r_len = [0u8; 1]; cursor.read_exact(&mut r_len)?;
                    let mut rkey = vec![0u8; r_len[0] as usize];
                    cursor.read_exact(&mut rkey)?;
                     let mut s_len = [0u8; 2]; cursor.read_exact(&mut s_len)?;
                     let mut subj = vec![0u8; u16::from_be_bytes(s_len) as usize];
                     cursor.read_exact(&mut subj)?;
                     
                     json!({
                        "did": author_did,
                        "time_us": time_us,
                        "kind": "commit",
                        "commit": {
                            "collection": "app.bsky.graph.listblock",
                            "operation": "create",
                            "rkey": String::from_utf8_lossy(&rkey),
                            "record": { "$type": "app.bsky.graph.listblock", "subject": String::from_utf8_lossy(&subj) }
                        }
                    })
                },
                0 | _ => { // Generic JSON
                    // eprintln!("Encountered Generic/Unknown Type: {}", type_byte[0]);
                    // [Len: 4] [Bytes...]                    // [Len: 4] [Bytes...]
                    let mut jlen_b = [0u8; 4];
                    cursor.read_exact(&mut jlen_b)?;
                    let jlen = u32::from_be_bytes(jlen_b) as usize;
                    let mut jdata = vec![0u8; jlen];
                    cursor.read_exact(&mut jdata)?;
                    
                    // Recover JSON
                    if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(&jdata) {
                        // Re-inject DID if missing (LBF strips it)
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("did".to_string(), json!(author_did));
                        }
                        val
                    } else {
                        json!({"error": "corrupt_json"})
                    }
                }
            };
            
            writeln!(writer, "{}", serde_json::to_string(&event)?)?;
            count += 1;
        }
    }
    
    eprintln!("Rehydrated {} events.", count);
    Ok(())
}

fn unpack_embed<R: Read>(reader: &mut R, resolver: &DIDResolver) -> Result<serde_json::Value> {
    let mut type_b = [0u8; 1];
    reader.read_exact(&mut type_b)?;
    unpack_embed_with_type(type_b[0], reader, resolver)
}

fn unpack_embed_with_type<R: Read>(type_id: u8, reader: &mut R, resolver: &DIDResolver) -> Result<serde_json::Value> {
    match type_id {
        1 => { // Quote
            // [Target:4][Col:1][CIDLen:2][CID][RkeyLen:2][Rkey]
            let mut t_b = [0u8; 4]; reader.read_exact(&mut t_b)?;
            let target_id = u32::from_be_bytes(t_b);
            let target_did = resolver.lookup_did(target_id).unwrap_or_else(|| format!("UNKNOWN:{}", target_id));

            // Col (New in V3)
            let mut col_b = [0u8; 1]; reader.read_exact(&mut col_b)?;
            let col_name = match col_b[0] {
                2 => "app.bsky.feed.post",
                11 => "app.bsky.feed.generator",
                12 => "app.bsky.graph.list",
                _ => "app.bsky.feed.post" // Fallback
            };
            
            let mut c_len = [0u8; 2]; reader.read_exact(&mut c_len)?;
            let mut cid_b = vec![0u8; u16::from_be_bytes(c_len) as usize];
            reader.read_exact(&mut cid_b)?;
            
            let mut r_len = [0u8; 2]; reader.read_exact(&mut r_len)?;
            let mut rkey_b = vec![0u8; u16::from_be_bytes(r_len) as usize];
            reader.read_exact(&mut rkey_b)?;
            
            let uri = format!("at://{}/{}/{}", target_did, col_name, String::from_utf8_lossy(&rkey_b));
            
            Ok(json!({
                "": "app.bsky.embed.record",
                "record": {
                    "cid": String::from_utf8_lossy(&cid_b),
                    "uri": uri
                }
            }))
        },
        2 => { // Images
            let mut count_b = [0u8; 1]; reader.read_exact(&mut count_b)?;
            let count = count_b[0] as usize;
            let mut imgs = Vec::new();
            for _ in 0..count {
                let mut a_len = [0u8; 2]; reader.read_exact(&mut a_len)?;
                let mut alt = vec![0u8; u16::from_be_bytes(a_len) as usize];
                reader.read_exact(&mut alt)?;
                
                let mut u_len = [0u8; 2]; reader.read_exact(&mut u_len)?;
                let mut url = vec![0u8; u16::from_be_bytes(u_len) as usize];
                reader.read_exact(&mut url)?;
                
                let mut asp = [0u8; 4]; reader.read_exact(&mut asp)?;
                let w = u16::from_be_bytes([asp[0], asp[1]]);
                let h = u16::from_be_bytes([asp[2], asp[3]]);
                
                let mut img_obj = json!({
                    "alt": String::from_utf8_lossy(&alt),
                    "image": { "": String::from_utf8_lossy(&url) }
                });
                if w > 0 && h > 0 {
                    if let Some(o) = img_obj.as_object_mut() {
                        o.insert("aspectRatio".to_string(), json!({"width": w, "height": h}));
                    }
                }
                imgs.push(img_obj);
            }
            Ok(json!({
                "": "app.bsky.embed.images",
                "images": imgs
            }))
        },
        3 => { // External
            let mut u_len = [0u8; 2]; reader.read_exact(&mut u_len)?;
            let mut url = vec![0u8; u16::from_be_bytes(u_len) as usize];
            reader.read_exact(&mut url)?;
            
            let mut t_len = [0u8; 2]; reader.read_exact(&mut t_len)?;
            let mut title = vec![0u8; u16::from_be_bytes(t_len) as usize];
            reader.read_exact(&mut title)?;
            
            let mut d_len = [0u8; 2]; reader.read_exact(&mut d_len)?;
            let mut desc = vec![0u8; u16::from_be_bytes(d_len) as usize];
            reader.read_exact(&mut desc)?;
            
            let mut th_len = [0u8; 2]; reader.read_exact(&mut th_len)?;
            let mut thumb = vec![0u8; u16::from_be_bytes(th_len) as usize];
            reader.read_exact(&mut thumb)?;
            
            Ok(json!({
                "": "app.bsky.embed.external",
                "external": {
                    "uri": String::from_utf8_lossy(&url),
                    "title": String::from_utf8_lossy(&title),
                    "description": String::from_utf8_lossy(&desc),
                    "thumb": { "": String::from_utf8_lossy(&thumb) }
                }
            }))
        },
        4 => { // RecordWithMedia
             let rec = unpack_embed(reader, resolver)?;
             let med = unpack_embed(reader, resolver)?;
             Ok(json!({
                 "": "app.bsky.embed.recordWithMedia",
                 "record": rec,
                 "media": med
             }))
        },
        5 => { // Video
             // [LinkLen: 2][Link][Aspect: 4][AltLen: 2][Alt]
             let mut u_len = [0u8; 2]; reader.read_exact(&mut u_len)?;
             let mut url = vec![0u8; u16::from_be_bytes(u_len) as usize];
             reader.read_exact(&mut url)?;

             let mut asp = [0u8; 4]; reader.read_exact(&mut asp)?;
             let w = u16::from_be_bytes([asp[0], asp[1]]);
             let h = u16::from_be_bytes([asp[2], asp[3]]);

             let mut a_len = [0u8; 2]; reader.read_exact(&mut a_len)?;
             let mut alt = vec![0u8; u16::from_be_bytes(a_len) as usize];
             reader.read_exact(&mut alt)?;

             Ok(json!({
                 "": "app.bsky.embed.video",
                 "video": { "": String::from_utf8_lossy(&url) },
                 "aspectRatio": { "width": w, "height": h },
                 "alt": String::from_utf8_lossy(&alt)
             }))
        },
        _ => Ok(serde_json::Value::Null)
    }
}
