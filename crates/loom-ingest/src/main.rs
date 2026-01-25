use anyhow::Result;
use futures::StreamExt;
use humansize::{format_size, DECIMAL};
use loom_core::IdentityDictionary;
use serde::Deserialize;
use std::time::Instant;
use tokio_util::codec::{FramedRead, LinesCodec};
use tracing::{info, warn};

// Only need the DID from the JSON for this phase
#[derive(Deserialize, Debug)]
struct PlcOp {
    did: String,
    #[serde(rename = "createdAt")]
    created_at: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    // Setup logging with default info level
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    info!("🧵 The Loom: Phase 1 (Identity Weaver) Starting...");
    
    // 1. Initialize our Dictionary
    let mut dictionary = IdentityDictionary::new();

    // 1b. Hydrate existing data so we don't lose history on resume
    info!("📂 Hydrating Identity Dictionary from disk... (This may take a moment)");
    let hydrate_start = Instant::now();
    
    if let Ok(count) = dictionary.hydrate("identity.fst") {
        if count > 0 {
             info!("✨ Hydrated {} identities in {:.2}s.", format_size(count, DECIMAL), hydrate_start.elapsed().as_secs_f64());
        }
    } else {
        info!("No existing dictionary found. Starting fresh.");
    }

    // Setup Graceful Shutdown
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        if let Ok(_) = tokio::signal::ctrl_c().await {
            let _ = shutdown_tx.send(true);
        }
    });
    
    let base_url = "https://plc.directory/export";
    let mut current_cursor: Option<String> = load_cursor().ok().flatten();
    info!("Resuming ingestion from cursor: {:?}", current_cursor);
    
    // Set a proper User-Agent to avoid being blocked by strict API firewalls
    static APP_USER_AGENT: &str = concat!(
        env!("CARGO_PKG_NAME"),
        "/",
        env!("CARGO_PKG_VERSION"),
    );

    let client = reqwest::Client::builder()
        .user_agent(APP_USER_AGENT)
        .build()?;

    let start = Instant::now();
    let mut total_count: u64 = 0;
    
    // PAGINATION LOOP
    loop {
        // Check for shutdown signal
        if *shutdown_rx.borrow() {
            info!("🛑 Shutdown signal received! Breaking loop to save progress...");
            break;
        }

        let url = if let Some(ref after) = current_cursor {
             format!("{}?after={}", base_url, after)
        } else {
             base_url.to_string()
        };

        info!("Connecting to PLC Directory chunk: {}", url);

        let res = client.get(&url).send().await;
        
        let res = match res {
            Ok(r) => r,
            Err(e) => {
                warn!("Request failed: {}. Sleeping 5s before retry...", e);
                tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;
                continue;
            }
        };
        
        if res.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            warn!("⚠️ Rate Limit Hit (429). Cooldown active: Sleeping 5 minutes...");
            tokio::time::sleep(tokio::time::Duration::from_secs(300)).await;
            continue;
        }

        if !res.status().is_success() {
            warn!("Failed to fetch export chunk: {}", res.status());
            break;
        }

        // 3. Set up the stream
        // Convert the HTTP byte stream into a Line stream
        let stream = res.bytes_stream().map(|result| {
            result.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
        });
        let reader = tokio_util::io::StreamReader::new(stream);
        let mut lines = FramedRead::new(reader, LinesCodec::new());

        let mut batch_count = 0;
        let mut last_timestamp = String::new();

        // 4. Consume the Chunk
        while let Some(line_result) = lines.next().await {
            match line_result {
                Ok(line) => {
                    // Parse strictly what we need. 
                    // If parsing fails (malformed line), skip it.
                    if let Ok(op) = serde_json::from_str::<PlcOp>(&line) {
                        dictionary.resolve(&op.did, true);
                        last_timestamp = op.created_at;
                        batch_count += 1;
                        total_count += 1;
                    }
                }
                Err(e) => {
                    warn!("Stream error: {}", e);
                    break;
                }
            }

            if total_count % 100_000 == 0 {
                let elapsed = start.elapsed().as_secs_f64();
                let rate = total_count as f64 / elapsed;
                info!(
                    "Processed {} ops | Rate: {:.0} ops/sec", 
                    format_size(total_count, DECIMAL), 
                    rate
                );
            }
        }

        info!("Batch complete. Count: {}. Last Timestamp: {}", batch_count, last_timestamp);

        // Terminate conditions
        if batch_count == 0 {
            info!("Received empty batch. Ingestion complete.");
            break;
        }
        
        // AUTO-CHECKPOINT: Every 500,000 items (Adjusted for high-speed ingest)
        // This ensures that if we crash hard (Panic/OOM), we only lose a small chunk.
        if total_count % 500_000 == 0 {
             info!("💾 Auto-Checkpointing database...");
             if let Err(e) = dictionary.compact("identity.fst") {
                 warn!("Checkpoint failed: {}", e);
             }
        }
        
        // Update cursor for next loop
        current_cursor = Some(last_timestamp.clone());
        if let Err(e) = save_cursor(&last_timestamp) {
            warn!("Failed to save cursor: {}", e);
        }

        // RATE LIMIT PROTECTION
        // 3000 req / 5 min = 10 req / sec.
        // History shows 150ms is too fast and triggers aggressive 429s.
        // Slowing to 500ms (2 req/sec) to stay under the radar and avoid the "penalty box".
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
    }

    let duration = start.elapsed();
    info!("✅ Ingestion Complete.");
    info!("Total Operations Processed: {}", total_count);
    info!("Time Taken: {:.2?}", duration);

    // 5. Compact to Disk
    // This is the moment of truth. Turning gigabytes of JSON into a tight FST.
    info!("💾 Compacting Identity Dictionary to 'identity.fst'...");
    let compact_start = Instant::now();
    
    dictionary.compact("identity.fst")?;
    
    let file = std::fs::File::open("identity.fst")?;
    let size = file.metadata()?.len();
    
    info!("🎉 Compaction Complete!");
    info!("Final Database Size: {}", format_size(size, DECIMAL));
    info!("Compaction Time: {:.2?}", compact_start.elapsed());

    Ok(())
}

fn load_cursor() -> Result<Option<String>> {
    let path = std::path::Path::new("ingest_cursor.txt");
    if path.exists() {
        let content = std::fs::read_to_string(path)?;
        let trimmed = content.trim().to_string();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(trimmed))
        }
    } else {
        Ok(None)
    }
}

fn save_cursor(cursor: &str) -> Result<()> {
    std::fs::write("ingest_cursor.txt", cursor)?;
    Ok(())
}
