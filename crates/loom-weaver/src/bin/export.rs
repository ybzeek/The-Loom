use anyhow::Result;
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Read, BufWriter, Write, Seek, SeekFrom};
use std::path::PathBuf;
use loom_core::archive::{LoomHeader, LoomFooter, IdentityTable, LOOM_VERSION_V5};

/// The Loom Export: Convert archives to Data Science formats (CSV)
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// The .loom file to export
    #[arg(short, long)]
    file: PathBuf,

    /// Output CSV file
    #[arg(short, long)]
    output: PathBuf,
}

/// DID resolver for v4/v5 compatibility
struct DIDResolver {
    embedded_table: Option<IdentityTable>,
    external_dict: Option<loom_core::dictionary::IdentityDictionary>,
}

impl DIDResolver {
    fn lookup_did(&self, id: u32) -> Option<String> {
        if let Some(table) = &self.embedded_table {
            if let Some(did) = table.get_did(id) {
                return Some(did.to_string());
            }
        }
        if let Some(dict) = &self.external_dict {
            return dict.lookup_did(id);
        }
        None
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    
    if !args.file.exists() {
        anyhow::bail!("File not found: {:?}", args.file);
    }

    let file = File::open(&args.file)?;
    let mut reader = BufReader::new(file);
    
    // Parse header to detect version
    let header = LoomHeader::read(&mut reader)?;
    eprintln!("Archive version: {}", header.version);
    
    // Setup DID resolver based on archive version
    let resolver = if header.version >= LOOM_VERSION_V5 && header.has_identity_table() {
        eprintln!("Reading embedded identity table...");
        reader.seek(SeekFrom::End(-(LoomFooter::SIZE as i64)))?;
        let footer = LoomFooter::read(&mut reader)?;
        
        if footer.identity_table_offset == 0 {
            anyhow::bail!("Archive has identity table flag but offset is 0");
        }
        
        reader.seek(SeekFrom::Start(footer.identity_table_offset))?;
        let mut compressed = vec![0u8; footer.identity_table_len as usize];
        reader.read_exact(&mut compressed)?;
        
        let actual_crc = loom_core::archive::crc32(&compressed);
        if actual_crc != footer.checksum {
            anyhow::bail!("Identity table checksum mismatch");
        }
        
        let table = IdentityTable::decompress(&compressed)?;
        eprintln!("Loaded {} identities", table.len());
        
        reader.seek(SeekFrom::Start(16))?;
        
        DIDResolver {
            embedded_table: Some(table),
            external_dict: None,
        }
    } else {
        eprintln!("Legacy archive, loading external identity.fst...");
        let mut dict = loom_core::dictionary::IdentityDictionary::new();
        if std::path::Path::new("identity.fst").exists() {
            dict.load_archive("identity.fst")?;
            dict.build_reverse_cache()?;
        }
        DIDResolver {
            embedded_table: None,
            external_dict: Some(dict),
        }
    };

    // Load ZSTD Dictionary
    let zstd_dict_data = std::fs::read("zstd_dictionary").unwrap_or_default();

    let outfile = File::create(&args.output)?;
    let mut writer = BufWriter::new(outfile);

    // CSV Header
    writeln!(writer, "timestamp_ingest,did,collection,created_at,language,content_length,content_sample")?;

    let mut count = 0;

    // Calculate shuttles end position
    let shuttles_end = if header.version >= LOOM_VERSION_V5 && header.has_identity_table() {
        reader.seek(SeekFrom::End(-(LoomFooter::SIZE as i64)))?;
        let footer = LoomFooter::read(&mut reader)?;
        reader.seek(SeekFrom::Start(16))?;
        Some(footer.identity_table_offset)
    } else {
        None
    };

    // Read Blocks
    loop {
        if let Some(end_pos) = shuttles_end {
            let current_pos = reader.stream_position()?;
            if current_pos >= end_pos {
                break;
            }
        }
        
        let mut ts_bytes = [0u8; 8];
        if reader.read_exact(&mut ts_bytes).is_err() { break; }
        let _timestamp = u64::from_be_bytes(ts_bytes);
        
        let mut id_bytes = [0u8; 4];
        reader.read_exact(&mut id_bytes)?;
        
        let mut len_bytes = [0u8; 4];
        reader.read_exact(&mut len_bytes)?;
        let len = u32::from_be_bytes(len_bytes) as usize;
        
        let mut payload = vec![0u8; len];
        reader.read_exact(&mut payload)?;
        
        // Decompress
        let mut decoder = zstd::stream::Decoder::with_dictionary(std::io::Cursor::new(&payload), &zstd_dict_data)?;
        let mut decompressed = Vec::new();
        decoder.read_to_end(&mut decompressed)?;
        
        // Parse Records
        let mut cursor = std::io::Cursor::new(decompressed);
        while cursor.position() < cursor.get_ref().len() as u64 {
            let mut type_byte = [0u8; 1];
            if cursor.read_exact(&mut type_byte).is_err() { break; }
            
            let mut auth_bytes = [0u8; 4];
            cursor.read_exact(&mut auth_bytes)?;
            let auth_id = u32::from_be_bytes(auth_bytes);
            
            let mut time_bytes = [0u8; 8];
            cursor.read_exact(&mut time_bytes)?;
            let time_us = u64::from_be_bytes(time_bytes);
            
            let author_did = resolver.lookup_did(auth_id).unwrap_or_else(|| format!("UNKNOWN_ID:{}", auth_id));
            let created_at = chrono::DateTime::from_timestamp(time_us as i64 / 1_000_000, (time_us % 1_000_000 * 1000) as u32)
                .unwrap_or_default()
                .to_rfc3339();
             
            match type_byte[0] {
                2 => { // Post
                    // [Flags: 1] [RkeyLen: 1] [Rkey...] [TextLen: 2] [Text...]
                    let mut flags = [0u8; 1];
                    cursor.read_exact(&mut flags)?;
                    
                    let mut rkey_len_b = [0u8; 1];
                    cursor.read_exact(&mut rkey_len_b)?;
                    let mut _post_rkey = vec![0u8; rkey_len_b[0] as usize];
                    cursor.read_exact(&mut _post_rkey)?;
                    
                    let mut text_len_b = [0u8; 2];
                    cursor.read_exact(&mut text_len_b)?;
                    let mut text_bytes = vec![0u8; u16::from_be_bytes(text_len_b) as usize];
                    cursor.read_exact(&mut text_bytes)?;
                    let text = String::from_utf8_lossy(&text_bytes).to_string();
                    
                    // Skip reply if present (Flag 0x01)
                    if (flags[0] & 0x01) != 0 {
                        let mut r_len_b = [0u8; 1];
                        cursor.read_exact(&mut r_len_b)?;
                        let mut root_b = vec![0u8; r_len_b[0] as usize];
                        cursor.read_exact(&mut root_b)?;
                        
                        let mut p_len_b = [0u8; 1];
                        cursor.read_exact(&mut p_len_b)?;
                        let mut parent_b = vec![0u8; p_len_b[0] as usize];
                        cursor.read_exact(&mut parent_b)?;
                    }

                    // Skip facets if present (Flag 0x02)
                    if (flags[0] & 0x02) != 0 {
                        let mut count_b = [0u8; 1];
                        cursor.read_exact(&mut count_b)?;
                        let f_count = count_b[0] as usize;
                        
                        for _ in 0..f_count {
                            let mut start_b = [0u8; 2]; cursor.read_exact(&mut start_b)?;
                            let mut end_b = [0u8; 2]; cursor.read_exact(&mut end_b)?;
                            let mut type_b = [0u8; 1]; cursor.read_exact(&mut type_b)?;
                            
                            match type_b[0] {
                                0 => { // Mention
                                    let mut did_b = [0u8; 4]; cursor.read_exact(&mut did_b)?;
                                },
                                1 => { // Link
                                    let mut l_b = [0u8; 2]; cursor.read_exact(&mut l_b)?;
                                    let mut uri = vec![0u8; u16::from_be_bytes(l_b) as usize];
                                    cursor.read_exact(&mut uri)?;
                                },
                                2 => { // Tag
                                    let mut l_b = [0u8; 1]; cursor.read_exact(&mut l_b)?;
                                    let mut tag = vec![0u8; l_b[0] as usize];
                                    cursor.read_exact(&mut tag)?;
                                },
                                _ => {}
                            }
                        }
                    }

                    // Skip embed if present (Flag 0x04)
                    if (flags[0] & 0x04) != 0 {
                        // Skip embed parsing - complex structure
                        // For now, just try to parse langs which comes after embed
                    }

                    // Languages (Flag 0x08)
                    let mut langs = Vec::new();
                    if (flags[0] & 0x08) != 0 {
                        let mut lang_count_b = [0u8; 1];
                        if cursor.read_exact(&mut lang_count_b).is_ok() {
                            let lang_count = lang_count_b[0];
                            for _ in 0..lang_count {
                                let mut lang_len_b = [0u8; 1];
                                if cursor.read_exact(&mut lang_len_b).is_ok() {
                                    let mut lang_bytes = vec![0u8; lang_len_b[0] as usize];
                                    if cursor.read_exact(&mut lang_bytes).is_ok() {
                                        langs.push(String::from_utf8_lossy(&lang_bytes).to_string());
                                    }
                                }
                            }
                        }
                    }
                    
                    let lang_str = langs.join("|");
                    let safe_text = text.replace("\"", "\"\"").replace("\n", " ");
                    let sample = if safe_text.chars().count() > 50 {
                        safe_text.chars().take(50).collect::<String>() + "..."
                    } else {
                        safe_text.clone()
                    };
                    
                    writeln!(writer, "{},{},app.bsky.feed.post,{},{},{},\"{}\"",
                        time_us,
                        author_did,
                        created_at,
                        lang_str,
                        text.len(),
                        sample
                    )?;
                    
                    count += 1;
                },
                1 | 4 => { // Like, Repost - skip
                    let mut target_b = [0u8; 4]; cursor.read_exact(&mut target_b)?;
                    let mut cid_len_b = [0u8; 2]; cursor.read_exact(&mut cid_len_b)?;
                    let mut cid = vec![0u8; u16::from_be_bytes(cid_len_b) as usize];
                    cursor.read_exact(&mut cid)?;
                    let mut rkey_len_b = [0u8; 2]; cursor.read_exact(&mut rkey_len_b)?;
                    let mut rkey = vec![0u8; u16::from_be_bytes(rkey_len_b) as usize];
                    cursor.read_exact(&mut rkey)?;
                },
                3 | 5 => { // Follow, Block - skip
                    let mut target_b = [0u8; 4]; cursor.read_exact(&mut target_b)?;
                },
                _ => break, // Unknown type
            }
        }
    }

    println!("✅ Exported {} records to {:?}", count, args.output);
    Ok(())
}
