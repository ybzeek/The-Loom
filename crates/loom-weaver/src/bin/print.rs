use anyhow::{Result};
use clap::Parser;
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::PathBuf;
use std::time::Instant;
use chrono::{DateTime, Utc};

/// The Loom Printing Press: Convert binary archives to readable HTML
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// The .loom file to print
    #[arg(short, long)]
    file: PathBuf,

    /// Output HTML file (defaults to stdout if not specified)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Limit number of posts to print
    #[arg(long, default_value = "1000")]
    limit: usize,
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
    record: Option<serde_json::Value>, 
}

fn main() -> Result<()> {
    let args = Args::parse();
    
    // Load ZSTD dictionary if available for speed
    let zstd_dict_data = std::fs::read("zstd_dictionary").unwrap_or_default();
    
    let path = args.file;
    if !path.exists() {
        eprintln!("Error: File not found: {:?}", path);
        return Ok(());
    }

    let file = File::open(&path)?;
    let mut reader = BufReader::new(file);

    // Setup Output
    // If output is provided, write to file, otherwise stdout
    let mut writer: Box<dyn Write> = if let Some(out_path) = args.output {
        Box::new(File::create(out_path)?)
    } else {
        Box::new(std::io::stdout())
    };

    // Write HTML Header
    writeln!(writer, r#"
<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="UTF-8">
    <meta name="viewport" content="width=device-width, initial-scale=1.0">
    <title>The Loom Archive</title>
    <style>
        body {{
            font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
            background-color: #161e27;
            color: #dbe4ee;
            max-width: 700px;
            margin: 0 auto;
            padding: 20px;
        }}
        .header {{
            border-bottom: 2px solid #2d3748;
            padding-bottom: 20px;
            margin-bottom: 30px;
        }}
        .post {{
            background-color: #1e2936;
            border: 1px solid #2d3748;
            border-radius: 12px;
            padding: 16px;
            margin-bottom: 16px;
            transition: transform 0.1s;
        }}
        .post:hover {{
            border-color: #4a5568;
        }}
        .meta {{
            color: #8b9bb4;
            font-size: 0.85em;
            margin-bottom: 8px;
            display: flex;
            justify-content: space-between;
        }}
        .did {{
            font-family: "Courier New", monospace;
            background: #2d3748;
            padding: 2px 6px;
            border-radius: 4px;
            font-size: 0.8em;
        }}
        .content {{
            font-size: 1.1em;
            line-height: 1.5;
            white-space: pre-wrap;
        }}
        .timestamp {{
            font-variant-numeric: tabular-nums;
        }}
        .footer {{
            text-align: center;
            color: #4a5568;
            margin-top: 50px;
            font-size: 0.8em;
        }}
    </style>
</head>
<body>
    <div class="header">
        <h1>🧵 The Loom Archive</h1>
        <p>Restored from binary artifact: <code>{:?}</code></p>
    </div>
"#, path)?;

    // Skip File Header (16 bytes)
    let mut file_header = [0u8; 16];
    if reader.read_exact(&mut file_header).is_err() {
        return Ok(());
    }

    let mut found_count = 0;
    
    loop {
        if found_count >= args.limit {
            break;
        }

        // [Time 8][ID 4][Len 4]
        let mut header = [0u8; 16]; 
        
        // Use read() to detect genuine EOF cleanly
        let n = reader.read(&mut header)?;
        if n == 0 { break; } // EOF
        if n != 16 {
            // Partial header at end of file - truncated?
            break; 
        }

        // Parse Len matches extract_chunk logic
        let ts = u64::from_be_bytes(header[0..8].try_into().unwrap());
        // let id = u32::from_be_bytes(header[8..12].try_into().unwrap());
        let len = u32::from_be_bytes(header[12..16].try_into().unwrap()) as usize;
        
        // Read Payload
        let mut compressed = vec![0u8; len];
        if let Err(_) = reader.read_exact(&mut compressed) {
             eprintln!("Warning: Truncated payload for record expecting {} bytes.", len);
             break;
        }

        // Decompress
        let mut decoder = zstd::stream::Decoder::with_dictionary(
            std::io::Cursor::new(compressed), 
            &zstd_dict_data
        )?;
        let mut decompressed = Vec::new();
        decoder.read_to_end(&mut decompressed)?;

        // Decode JSON
        if let Ok(event) = serde_json::from_slice::<PartialEvent>(&decompressed) {
            if event.kind == "commit" {
                if let Some(commit) = event.commit {
                    if commit.collection == "app.bsky.feed.post" {
                        if let Some(record) = commit.record {
                             if let Some(text) = record.get("text").and_then(|t| t.as_str()) {
                                let created_at = record.get("createdAt")
                                    .and_then(|t| t.as_str())
                                    .unwrap_or("Unknown Date");

                                // Write Post HTML
                                writeln!(writer, r#"
    <div class="post">
        <div class="meta">
            <span class="did" title="{}">{}</span>
            <span class="timestamp">{}</span>
        </div>
        <div class="content">{}</div>
    </div>
"#, 
                                    event.did, 
                                    shorten_did(&event.did), 
                                    created_at, 
                                    html_escape(text)
                                )?;
                                found_count += 1;
                             }
                        }
                    }
                }
            }
        }
    }

    writeln!(writer, r#"
    <div class="footer">
        Generated by <strong>The Loom Printing Press</strong>.<br>
        End of Transmission.
    </div>
</body>
</html>
"#)?;

    println!("Printed {} posts to output.", found_count);

    Ok(())
}

fn shorten_did(did: &str) -> String {
    if did.len() > 16 {
        format!("{}...{}", &did[0..8], &did[did.len()-4..])
    } else {
        did.to_string()
    }
}

fn html_escape(input: &str) -> String {
    input.replace("&", "&amp;")
         .replace("<", "&lt;")
         .replace(">", "&gt;")
         .replace("\"", "&quot;")
         .replace("'", "&#39;")
}
