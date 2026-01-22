use anyhow::Result;
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::PathBuf;
use std::collections::{HashMap, HashSet};
use humansize::{format_size, DECIMAL};
use std::time::Instant;

/// The Loom Census: Demographic analysis of the archives
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Path to a specific .loom file (optional, defaults to all in archives/)
    #[arg(short, long)]
    file: Option<PathBuf>,
}

#[derive(serde::Deserialize, Debug)]
struct PartialEvent {
    #[serde(default)]
    did: String,
    // kind: String,
    #[serde(default)]
    commit: Option<CommitInfo>,
}

#[derive(serde::Deserialize, Debug)]
struct CommitInfo {
    collection: String,
    #[serde(default)]
    record: Option<Record>, 
}

#[derive(serde::Deserialize, Debug)]
struct Record {
    #[serde(default)]
    langs: Option<Vec<String>>,
    // text: Option<String>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    
    // Auto-discover files if not provided
    let mut files = Vec::new();
    if let Some(f) = args.file {
        files.push(f);
    } else {
        let paths: Vec<_> = std::fs::read_dir("archives")?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|e| e == "loom").unwrap_or(false))
            .collect();
        files = paths;
    }

    if files.is_empty() {
        eprintln!("⚠️ No archives found to survey.");
        return Ok(());
    }

    println!("📊 Conducting Census on {} artifact(s)...", files.len());
    let zstd_dict_data = std::fs::read("zstd_dictionary").unwrap_or_default();
    
    // Stats Containers
    let mut unique_dids = HashSet::new();
    let mut lang_counts = HashMap::new();
    let mut collection_counts = HashMap::new();
    let mut total_events = 0;
    let mut total_bytes = 0;
    
    let start_time = Instant::now();

    for path in files {
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(_) => continue,
        };
        let mut reader = BufReader::new(file);
        
        // Skip Header
        let mut file_header = [0u8; 16];
        if reader.read_exact(&mut file_header).is_err() { continue; }

        loop {
            // [Time 8][ID 4][Len 4]
            let mut header = [0u8; 16]; 
            let n = reader.read(&mut header)?;
            if n == 0 { break; } 
            if n != 16 { break; }

            let len = u32::from_be_bytes(header[12..16].try_into().unwrap()) as usize;
            
            let mut compressed = vec![0u8; len];
            if reader.read_exact(&mut compressed).is_err() { break; }

            total_events += 1;
            total_bytes += 16 + len;

            // Decompress (Expensive but necessary for deep inspection)
            // For a faster census, we could skip decompression and just count IDs from header,
            // but we want Language data.
            let mut decoder = zstd::stream::Decoder::with_dictionary(
                std::io::Cursor::new(compressed), 
                &zstd_dict_data
            );
            
            // If decompression fails, just skip
            let mut decompressed = Vec::with_capacity(len * 2);
            if let Ok(mut dec) = decoder {
                if dec.read_to_end(&mut decompressed).is_ok() {
                    if let Ok(event) = serde_json::from_slice::<PartialEvent>(&decompressed) {
                        // 1. Count Identity
                        unique_dids.insert(event.did);

                        if let Some(commit) = event.commit {
                            // 2. Count Collection Type
                            *collection_counts.entry(commit.collection.clone()).or_insert(0) += 1;

                            // 3. Count Languages (if Post)
                            if commit.collection == "app.bsky.feed.post" {
                                if let Some(record) = commit.record {
                                    if let Some(langs) = record.langs {
                                        for lang in langs {
                                            *lang_counts.entry(lang).or_insert(0) += 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let elapsed = start_time.elapsed();
    
    println!("\n📜 CENSUS REPORT");
    println!("========================================");
    println!("⏱  Time Taken:       {:.2?}", elapsed);
    println!("💾 Data Surveyed:    {} (Compressed)", format_size(total_bytes, DECIMAL));
    println!("📦 Total Artifacts:  {}", total_events);
    println!("👥 Unique Identities: {}", unique_dids.len());
    
    println!("\n🗣  Top 5 Languages:");
    let mut sorted_langs: Vec<_> = lang_counts.iter().collect();
    sorted_langs.sort_by(|a, b| b.1.cmp(a.1));
    for (lang, count) in sorted_langs.iter().take(5) {
        println!("   - {:<5} : {}", lang, count);
    }

    println!("\n📚 Collection Types:");
    let mut sorted_colls: Vec<_> = collection_counts.iter().collect();
    sorted_colls.sort_by(|a, b| b.1.cmp(a.1));
    for (coll, count) in sorted_colls.iter().take(5) {
        let name = coll.replace("app.bsky.", "");
        println!("   - {:<20} : {}", name, count);
    }
    println!("========================================");

    Ok(())
}
