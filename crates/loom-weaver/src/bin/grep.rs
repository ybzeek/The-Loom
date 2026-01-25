use anyhow::Result;
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::PathBuf;
use loom_core::IdentityDictionary;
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

    /// Filter by Collection (e.g., app.bsky.feed.like)
    #[arg(long)]
    collection: Option<String>,

    /// Path to a specific .loom file (optional, defaults to auto-discovery in archives/)
    #[arg(short, long)]
    file: Option<PathBuf>,

    /// Show full JSON output for matches (default is summary)
    #[arg(short, long)]
    verbose: bool,
}

#[derive(serde::Deserialize, Debug)]
struct PartialEvent {
    #[serde(default)]
    did: String,
    kind: String,
    #[serde(default)]
    commit: Option<CommitInfo>,
}

#[derive(serde::Deserialize, Debug)]
struct CommitInfo {
    collection: String,
    rkey: String,
    #[serde(default)]
    record: Option<serde_json::Value>, 
}

fn main() -> Result<()> {
    let args = Args::parse();
    
    // 1. Setup Dictionary
    // We need this to resolve compressed IDs back to DIDs for filtering
    let mut dict = IdentityDictionary::new();
    // We try to load, but strict failure isn't necessary if we are just searching text
    let _ = dict.load_archive("identity.fst"); 

    // 2. Identify Files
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
    
    let zstd_dict_data = std::fs::read("zstd_dictionary").unwrap_or_default();
    let start_time = Instant::now();
    
    let matches = AtomicUsize::new(0);
    let scanned_events = AtomicUsize::new(0);
    let scanned_bytes = AtomicUsize::new(0);

    // Pre-calculate the ID for the DID if we are filtering by DID
    // This allows us to do the fast integer check inside the loop without looking up the dict every time
    // (Though dict lookup is fast, avoiding it is faster)
    let target_did_id = if let Some(d) = &args.did {
        if let Some(id) = dict.lookup(d) {
            Some(id)
        } else {
            // DID filter is set, but DID not found in our dictionary.
            // If the DID is not in the dictionary, it cannot possibly be in the compressed archives (by definition of the format).
            // However, it MIGHT be in a new file that has a local dictionary... but our format uses global dict.
            // For safety, we should probably output a warning or just proceed.
            // Assuming global dictionary consistency:
            eprintln!("⚠️ Warning: DID '{}' not found in identity.fst. It may not exist in these archives.", d);
            None
        }
    } else {
        None
    };

    files.par_iter().for_each(|path| {
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("Error opening {:?}: {}", path, e);
                return;
            }
        };
        let mut reader = BufReader::new(file);
        
        // Skip File Header (16 bytes)
        let mut file_header = [0u8; 16];
        if reader.read_exact(&mut file_header).is_err() { return; }

        loop {
            // [Time 8][ID 4][Len 4]
            let mut header = [0u8; 16]; 
            if reader.read_exact(&mut header).is_err() { break; }
            
            // Time is header[0..8]
            let id = u32::from_be_bytes(header[8..12].try_into().unwrap());
            let size = u32::from_be_bytes(header[12..16].try_into().unwrap()) as usize;
            
            let mut payload = vec![0u8; size];
            if reader.read_exact(&mut payload).is_err() { break; }
            
            scanned_events.fetch_add(1, Ordering::Relaxed);
            scanned_bytes.fetch_add(size + 16, Ordering::Relaxed);

            // Optimization: Filter by DID ID
            if args.did.is_some() {
                // If we resolved the ID globally:
                if let Some(target_id) = target_did_id {
                    if id != target_id {
                         continue;
                    }
                } else {
                    // DID was not in dictionary.
                    continue; 
                }
            }

            // Decompress
            let mut decoder = zstd::stream::Decoder::with_dictionary(Cursor::new(&payload), &zstd_dict_data)
                .map_err(|e| anyhow::anyhow!("Decompress init failed: {}", e))
                .unwrap_or_else(|e| panic!("{}", e));
            let mut json_bytes = Vec::new();
            if decoder.read_to_end(&mut json_bytes).is_err() { continue; }

            // Search
            let is_match = if let Some(query) = &args.query {
                if let Ok(s) = std::str::from_utf8(&json_bytes) {
                     s.to_lowercase().contains(&query.to_lowercase())
                } else {
                    false
                }
            } else {
                true 
            };

            if is_match {
                if args.did.is_some() || args.collection.is_some() || args.verbose {
                    if let Ok(val) = serde_json::from_slice::<PartialEvent>(&json_bytes) {
                        
                        if let Some(target_col) = &args.collection {
                            if let Some(commit) = &val.commit {
                                if !commit.collection.contains(target_col) {
                                    continue;
                                }
                            } else {
                                continue; // No commit info, skip collection check
                            }
                        }

                        let m_count = matches.fetch_add(1, Ordering::Relaxed) + 1;
                        if args.verbose {
                            println!("{}", String::from_utf8_lossy(&json_bytes));
                        } else {
                             if let Some(c) = &val.commit {
                                 let text = if let Some(rec) = &c.record {
                                     rec.get("text").and_then(|t| t.as_str()).unwrap_or("[No Text]").chars().take(60).collect::<String>()
                                 } else {
                                     "Wait...".to_string()
                                 };
                                 // Adding file name might be useful too
                                 let filename = path.file_name().unwrap().to_string_lossy();
                                 println!("[{}] Match #{}: {} | {}", filename, m_count, c.collection, text);
                             }
                        }
                    }
                } else {
                    // Just text match
                    let m_count = matches.fetch_add(1, Ordering::Relaxed) + 1;
                    let text = String::from_utf8_lossy(&json_bytes);
                    let filename = path.file_name().unwrap().to_string_lossy();
                    // Clean up newlines for the summary
                    let clean_text: String = text.chars().map(|c| if c == '\n' { ' ' } else { c }).take(100).collect();
                    println!("[{}] Match #{}: ...{}...", filename, m_count, clean_text);
                }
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
