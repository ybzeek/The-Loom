use anyhow::Result;
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Read, BufWriter, Write};
use std::path::PathBuf;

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
    text: Option<String>,
    createdAt: Option<String>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    
    // Load ZSTD Dictionary
    let zstd_dict_data = std::fs::read("zstd_dictionary").unwrap_or_default();
    
    if !args.file.exists() {
        eprintln!("Error: File not found: {:?}", args.file);
        return Ok(());
    }

    let file = File::open(&args.file)?;
    let mut reader = BufReader::new(file);

    let outfile = File::create(&args.output)?;
    let mut writer = BufWriter::new(outfile);

    // CSV Header
    writeln!(writer, "timestamp_ingest,did,collection,created_at,language,content_length,content_sample")?;

    let mut count = 0;

    // Skip File Header
    let mut file_header = [0u8; 16];
    if reader.read_exact(&mut file_header).is_err() { return Ok(()); }

    loop {
        // [Time 8][ID 4][Len 4]
        let mut header = [0u8; 16]; 
        let n = reader.read(&mut header)?;
        if n == 0 { break; }

        let ts = u64::from_be_bytes(header[0..8].try_into().unwrap());
        let len = u32::from_be_bytes(header[12..16].try_into().unwrap()) as usize;
        
        let mut compressed = vec![0u8; len];
        if reader.read_exact(&mut compressed).is_err() { break; }

        // Decompress
        let decoder = zstd::stream::Decoder::with_dictionary(
            std::io::Cursor::new(compressed), 
            &zstd_dict_data
        );

        let mut decompressed = Vec::with_capacity(len * 2);
        if let Ok(mut dec) = decoder {
            if dec.read_to_end(&mut decompressed).is_ok() {
                if let Ok(event) = serde_json::from_slice::<PartialEvent>(&decompressed) {
                    if let Some(commit) = event.commit {
                        if commit.collection == "app.bsky.feed.post" {
                            if let Some(rec) = commit.record {
                                // Extract Fields
                                let lang = rec.langs.as_ref().map(|l| l.join("|")).unwrap_or_default();
                                let text = rec.text.unwrap_or_default();
                                let created = rec.createdAt.unwrap_or_default();
                                
                                // CSV Safe String (Escape quotes)
                                let safe_text = text.replace("\"", "\"\"").replace("\n", " ");
                                
                                // Safe substring for multi-byte UTF-8
                                let sample = if safe_text.chars().count() > 50 {
                                    safe_text.chars().take(50).collect::<String>() + "..." 
                                } else {
                                    safe_text
                                };

                                writeln!(writer, "{},{},{},{},{},{},\"{}\"", 
                                    ts,
                                    event.did,
                                    commit.collection,
                                    created,
                                    lang,
                                    text.len(),
                                    sample
                                )?;
                                
                                count += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    println!("✅ Exported {} records to {:?}", count, args.output);
    Ok(())
}
