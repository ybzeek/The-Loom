use anyhow::{Result, Context};
use futures_util::StreamExt;
use tokio_tungstenite::{connect_async, tungstenite::protocol::Message};
use tracing::{info, warn, error};
use url::Url;
use std::time::{Instant, Duration};
use humansize::{format_size, DECIMAL};
use std::io::Cursor;
use loom_core::IdentityDictionary;
use std::sync::{Arc, RwLock};
use clap::Parser;

// Import our Shuttle (The Recorder)
mod shuttle;
use shuttle::Shuttle;

// 1. Request Zstd compression from Jetstream to save bandwidth
const JETSTREAM_BASE_URL: &str = "wss://jetstream2.us-east.bsky.network/subscribe?compress=true";

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Start recording from a past point in time (ISO 8601, e.g. 2026-01-22T12:00:00Z)
    /// This allows backfilling events ("Time Travel").
    #[arg(short, long)]
    replay_from: Option<String>,

    /// Filter out 'app.bsky.feed.like' events to save space (~50% reduction)
    #[arg(long)]
    exclude_likes: bool,

    /// Filter out 'app.bsky.graph.follow' events
    #[arg(long)]
    exclude_follows: bool,
}

#[derive(serde::Deserialize, Debug)]
struct JetstreamEvent {
    did: String,
    // We only need the DID to route it. The rest remains a mystery blob.
}

#[tokio::main]
async fn main() -> Result<()> {
    // Setup logging
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")); 
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let args = Args::parse();

    // Calculate Cursor if requested
    let cursor = if let Some(ts) = &args.replay_from {
        let dt = chrono::DateTime::parse_from_rfc3339(&format!("{ts}Z"))
            .or_else(|_| chrono::DateTime::parse_from_rfc3339(ts))
            .context("Invalid 'replay-from' format. Use ISO 8601.")?;
        let micros = dt.timestamp_micros();
        info!("⏪ Time Travel Enabled! Replaying history from: {} (Cursor: {})", ts, micros);
        Some(micros)
    } else {
        None
    };

    info!("🧵 loom-weaver: The Recorder is starting...");

    // 1. Load the Dictionary (The Brain)
    // We wrap it in a Lock so we can update it live.
    let dictionary = IdentityDictionary::new();
    let dictionary = Arc::new(RwLock::new(dictionary));
    
    info!("📂 Loading Identity Archive (mmap)...");
    match dictionary.write() {
        Ok(mut guard) => {
            guard.load_archive("identity.fst").ok();
            if let Ok(count) = guard.hydrate("identity.fst") {
                info!("✨ Hydrated {} identities from previous session.", count);
            }
        }
        Err(e) => error!("Failed to lock dictionary for loading: {}", e),
    }

    // 2. Initialize the Shuttle (The Writer)
    info!("💾 Initializing Shuttle (Disk Recorder)...");
    let mut shuttle = Shuttle::new("archives")?;

    // Load Zstd Dictionary
    let zstd_dict_data = std::fs::read("zstd_dictionary")
        .context("Missing 'zstd_dictionary'. Please download it from Jetstream repo.")?;
    info!("📖 Loaded Zstd Dictionary ({} bytes)", zstd_dict_data.len());

    let mut url_str = JETSTREAM_BASE_URL.to_string();
    if let Some(c) = cursor {
        url_str = format!("{}&cursor={}", url_str, c);
    }

    info!("🌐 Connecting to Jetstream (Compressed)... URL: {}", url_str);
    let url = Url::parse(&url_str)?;
    let (ws_stream, response) = connect_async(url).await?;
    
    info!("✅ Connected! Status: {}", response.status());
    
    let (_, mut read) = ws_stream.split();

    let start = Instant::now();
    let mut count: u64 = 0;
    let mut bytes_total: u64 = 0;
    let mut last_tick = Instant::now();
    let mut last_count = 0;

    info!("🎥 Rolling Camera. Recording to 'archives/'...");

    // Optimization: Pre-digest the Zstd dictionary for bulk compression
    let mut compressor = zstd::bulk::Compressor::with_dictionary(3, &zstd_dict_data)?;

    while let Some(msg) = read.next().await {
        match msg {
            Ok(Message::Binary(bin)) => {
                 // 1. We received a Zstd blob.
                 // Decode with the official Dictionary
                 let mut decoder = zstd::stream::Decoder::with_dictionary(Cursor::new(&bin), &zstd_dict_data)?;
                 let mut json_bytes = Vec::new(); // In prod, reuse this buffer!
                 
                 if let Ok(_) = std::io::Read::read_to_end(&mut decoder, &mut json_bytes) {
                     // 2. Parse JSON fully (to Value so we can strip fields)
                     if let Ok(mut json_value) = serde_json::from_slice::<serde_json::Value>(&json_bytes) {
                         
                         // FILTERING (Space Saving)
                         if args.exclude_likes || args.exclude_follows {
                             // Check for commit first (most common)
                             if let Some("commit") = json_value.get("kind").and_then(|k| k.as_str()) {
                                  if let Some(res) = json_value.get("commit").and_then(|c| c.get("collection")).and_then(|s| s.as_str()) {
                                      if args.exclude_likes && res == "app.bsky.feed.like" { continue; }
                                      if args.exclude_follows && res == "app.bsky.graph.follow" { continue; }
                                  }
                             }
                         }

                         // Extract DID
                         let did_str = json_value.get("did")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());

                         if let Some(did) = did_str {
                             // 3. Resolve Identity (Read/Write)
                             let loom_id = {
                                 // A. Try Read Lock first (Fast Path)
                                 let id_opt = if let Ok(guard) = dictionary.read() {
                                     guard.lookup(&did)
                                 } else { None };

                                 if let Some(id) = id_opt {
                                     Some(id)
                                 } else {
                                     // B. Not found? Upgrade to Write Lock (Slow Path)
                                     // We mint a new ID for this new user.
                                     if let Ok(mut guard) = dictionary.write() {
                                         guard.resolve(&did, true)
                                     } else {
                                         None
                                     }
                                 }
                             };

                             if let Some(id) = loom_id {
                                 // 4a. Optimize: Strip redundant DID from Payload
                                 if let Some(obj) = json_value.as_object_mut() {
                                     obj.remove("did");
                                 }

                                 // 4b. Optimize: Re-Serialize (Normalizes Key Order)
                                 let optimized_json = serde_json::to_vec(&json_value).unwrap_or(json_bytes);

                                 // 4c. Optimize: Re-Compress
                                 // We use bulk compressor to avoid parsing dictionary every time
                                 let optimized_blob = match compressor.compress(&optimized_json) {
                                     Ok(b) => b,
                                     Err(e) => {
                                         warn!("Compression failed: {}", e);
                                         continue;
                                     }
                                 };

                                 // 5. Write the OPTIMIZED blob to disk
                                 if let Err(e) = shuttle.write_record(id, &optimized_blob) {
                                     error!("Failed to write record: {}", e);
                                 }
                                 
                                 count += 1;
                                 bytes_total += optimized_blob.len() as u64;
                             } else {
                                 warn!("Failed to resolve ID for {}", did);
                             }
                         } else {
                             warn!("Event missing 'did' field");
                         }
                     } else {
                         // Only warn if parsing failed but decompression worked
                         warn!("Failed to parse JSON"); 
                     }
                 } else {
                     warn!("Decompression error");
                 }
                 
                 // Stats
                 if count > 0 && count % 2000 == 0 {
                    let now = Instant::now();
                    if now.duration_since(last_tick) >= Duration::from_secs(1) {
                        let elapsed = now.duration_since(last_tick).as_secs_f64();
                        let ops_per_sec = (count - last_count) as f64 / elapsed;
                        let total_time = start.elapsed().as_secs();
                        
                        info!(
                            "Rec: {} | Speed: {:.0} ops/s | Vol: {} | T: {}s",
                            count,
                            ops_per_sec,
                            format_size(bytes_total, DECIMAL),
                            total_time
                        );
                        
                        last_tick = now;
                        last_count = count;
                    }
                }
            }
            Ok(Message::Close(_)) => {
                warn!("Server closed connection.");
                break;
            }
            Err(e) => {
                error!("Connection error: {}", e);
                break;
            }
            _ => {} // Ignore text messages or pings
        }
    }

    Ok(())
}
