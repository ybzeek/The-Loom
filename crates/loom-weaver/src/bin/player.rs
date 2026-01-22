use anyhow::{Context, Result};
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::PathBuf;
use loom_core::IdentityDictionary;
use std::time::{UNIX_EPOCH, Duration};
use humansize::{format_size, DECIMAL};

/// The Loom Player: Replays .loom archive files
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Path to the .loom file to play
    #[arg(short, long)]
    file: Option<PathBuf>,

    /// Auto-discover files in 'archives/' based on time
    #[arg(long, conflicts_with = "file")]
    discover: bool,

    /// Start timestamp (ISO 8601, e.g., "2026-01-22T14:00:00")
    #[arg(long)]
    since: Option<String>,

    /// End timestamp (ISO 8601)
    #[arg(long)]
    until: Option<String>,

    /// Scan mode: Only scan headers to find time range, do not decompress/print
    #[arg(long)]
    scan_only: bool,

    /// Verbose output (print full JSON)
    #[arg(short, long)]
    verbose: bool,
}

// Magic bytes verify
const LOOM_MAGIC: &[u8] = b"LOOM";

#[derive(serde::Deserialize, Debug)]
struct PartialEvent {
    did: String,
    kind: String,
    #[serde(default)]
    commit: Option<CommitInfo>,
}

#[derive(serde::Deserialize, Debug)]
struct CommitInfo {
    collection: String,
    rkey: String,
}

fn main() -> Result<()> {
    let args = Args::parse();
    
    // Parse time window
    let start_micros = if let Some(s) = &args.since {
        chrono::DateTime::parse_from_rfc3339(&format!("{s}Z"))
            .or_else(|_| chrono::DateTime::parse_from_rfc3339(s))
            .context("Invalid 'since' format. Use ISO 8601 (e.g. 2026-01-22T14:30:00Z)")?
            .timestamp_micros() as u64
    } else {
        0
    };

    let end_micros = if let Some(u) = &args.until {
        chrono::DateTime::parse_from_rfc3339(&format!("{u}Z"))
            .or_else(|_| chrono::DateTime::parse_from_rfc3339(u))
            .context("Invalid 'until' format")?
            .timestamp_micros() as u64
    } else {
        u64::MAX
    };

    // Determine files to play
    let mut files = Vec::new();
    if let Some(f) = args.file {
        files.push(f);
    } else if args.discover {
        // Simple discovery: grab all .loom files in archives/
        let mut paths: Vec<_> = std::fs::read_dir("archives")?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|e| e == "loom").unwrap_or(false))
            .collect();
        paths.sort();
        files = paths;
        println!("🔎 Discovered {} archive files", files.len());
    } else {
        anyhow::bail!("Must provide --file or --discover");
    }
    
    // Load Dictionaries
    println!("📂 Loading Identity Dictionary...");
    let mut dict = IdentityDictionary::new();
    dict.load_archive("identity.fst").ok();
    
    let zstd_dict = std::fs::read("zstd_dictionary")
        .context("Missing 'zstd_dictionary'")?;
    
    // Stats
    let mut total_events = 0;
    let mut skipped_events = 0;

    for path in files {
        let file_name = path.file_name().unwrap_or_default().to_string_lossy();
        println!("📼 Opening Tape: {:?}", file_name);
        
        // Optimization: Check filename if it gives hints?
        // skipping for now to be robust.

        let file = File::open(&path)?;
        let mut reader = BufReader::new(file);

        // 3. Verify Header
        let mut magic = [0u8; 4];
        if reader.read_exact(&mut magic).is_err() { continue; }
        if magic != LOOM_MAGIC {
            eprintln!("⚠️ Invalid file format in {:?}. Skipping.", path);
            continue;
        }
        
        let mut meta = [0u8; 12];
        reader.read_exact(&mut meta)?;
        let _version = u16::from_be_bytes([meta[0], meta[1]]);

        loop {
            // A. Read Timestamp (u64)
            let mut ts_buf = [0u8; 8];
            if reader.read_exact(&mut ts_buf).is_err() { 
                break; // End of file (clean)
            }
            let ts_micros = u64::from_be_bytes(ts_buf);
            
            // Check Time Window
            if ts_micros > end_micros {
                println!("⏹️  Reached 'until' timestamp in this file. Moving to next.");
                break;
            }

            // B. Read LoomID (u32)
            let mut id_buf = [0u8; 4];
            if let Err(e) = reader.read_exact(&mut id_buf) {
                 if e.kind() == std::io::ErrorKind::UnexpectedEof { break; } return Err(e.into());
            }
            let id = u32::from_be_bytes(id_buf);
            
            // C. Read Length (u32)
            let mut len_buf = [0u8; 4];
            if let Err(e) = reader.read_exact(&mut len_buf) {
                 if e.kind() == std::io::ErrorKind::UnexpectedEof { break; } return Err(e.into());
            }
            let len = u32::from_be_bytes(len_buf) as usize;
            
            // Optimization: If before start time, skip payload without reading/allocating
            if ts_micros < start_micros {
                if let Err(e) = reader.seek_relative(len as i64) {
                     // Fallback 
                     let mut skip = vec![0u8; len];
                     reader.read_exact(&mut skip)?;
                }
                skipped_events += 1;
                continue;
            }

             if args.scan_only {
                 // Even if in window, if scan_only, just skip
                 reader.seek_relative(len as i64)?;
                 total_events += 1;
                 continue;
            }
            
            // D. Read Payload
            let mut payload = vec![0u8; len];
            if let Err(e) = reader.read_exact(&mut payload) {
                if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    eprintln!("⚠️  Warning: Truncated record detected (Payload). End of recording.");
                    break;
                }
                return Err(e.into());
            }
            
            // E. Process
            let mut decoder = zstd::stream::Decoder::with_dictionary(Cursor::new(&payload), &zstd_dict)?;
            let mut json = String::new();
            if decoder.read_to_string(&mut json).is_ok() {
                if args.verbose {
                    println!("---------------------------------------------------");
                    println!("TIME: {} | USER: #{}", ts_micros, id);
                    println!("{}", json);
                } else {
                    if let Ok(evt) = serde_json::from_str::<PartialEvent>(&json) {
                        let action = if let Some(c) = evt.commit {
                            format!("{} ({})", c.collection, c.rkey)
                        } else {
                            evt.kind
                        };
                        println!("[{}] User #{} -> {}", ts_micros, id, action);
                    }
                }
            } else {
                eprintln!("⚠️ Decompression error at {}", ts_micros);
            }
            
            total_events += 1;
        }
    }
    
    println!("🏁 Playback Complete. {} events processed. {} skipped.", total_events, skipped_events);
    Ok(())
}
