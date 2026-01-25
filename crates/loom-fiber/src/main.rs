use anyhow::Result;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{info, warn};
use warp::Filter;
use std::collections::HashSet;
use std::path::PathBuf;
use clap::{Parser, Subcommand};
use std::io::Write;

#[derive(Parser)]
#[command(author, version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start a Witness Node (Server)
    Serve {
        #[arg(long, default_value_t = 3030)]
        port: u16,
        
        /// Public URL reachable by other peers (e.g. http://1.2.3.4:3030)
        #[arg(long)]
        public_url: Option<String>,

        /// The Index Service URL to announce to
        #[arg(long)]
        index: Option<String>,
    },
    /// Sync (Download) archives from a peer
    Sync {
        /// The peer URL (e.g. http://192.168.1.5:3030)
        peer: String,
    },
}

// The loom-fiber node state
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
struct ArchiveRecord {
    filename: String,
    start_time: u64,
    size_bytes: u64,
}

#[derive(serde::Serialize)]
struct FiberNode {
    id: String,
    archives: Vec<ArchiveRecord>,
    peers: HashSet<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize logging
    if std::env::var("RUST_LOG").is_err() {
        std::env::set_var("RUST_LOG", "info");
    }
    tracing_subscriber::fmt::init();
    
    let args = Cli::parse();

    match args.command {
        Commands::Serve { port, public_url, index } => serve(port, public_url, index).await,
        Commands::Sync { peer } => sync_from_peer(&peer).await,
    }
}

async fn serve(port: u16, public_url: Option<String>, index_url: Option<String>) -> Result<()> {
    info!("🧶 loom-fiber: The Witness Network is initializing...");

    let node_id = uuid::Uuid::new_v4().to_string();
    info!("🆔 Node ID: {}", node_id);

    // Initial Scan
    let archives = scan_archives("archives")?;
    info!("📚 Found {} local archives.", archives.len());

    let node = Arc::new(RwLock::new(FiberNode {
        id: node_id.clone(),
        archives,
        peers: HashSet::new(),
    }));

    // Start Announcer (Background Task)
    if let Some(idx_url) = index_url {
        let node_ref = node.clone();
        // Determine our public URL
        let my_url = public_url.unwrap_or_else(|| format!("http://127.0.0.1:{}", port));
        
        info!("📡 Announcing availability to Index: {}", idx_url);
        
        tokio::spawn(async move {
            let client = reqwest::Client::new();
            loop {
                // Gather holdings
                let holdings_secs: Vec<u64> = {
                    let guard = node_ref.read().await;
                    guard.archives.iter().map(|a| a.start_time / 1_000_000).collect()
                };
                
                let body = serde_json::json!({
                    "id": node_id,
                    "url": my_url,
                    "holdings": holdings_secs
                });

                match client.post(format!("{}/announce", idx_url))
                    .json(&body)
                    .send()
                    .await 
                {
                    Ok(res) => {
                        if res.status().is_success() {
                            info!("✅ Heartbeat sent to Index.");
                        } else {
                            warn!("⚠️ Index rejected heartbeat: {}", res.status());
                        }
                    }
                    Err(e) => warn!("❌ Failed to contact Index: {}", e),
                }

                tokio::time::sleep(tokio::time::Duration::from_secs(30)).await;
            }
        });
    }

    // Route: GET /status
    let status_route = warp::path("status").map(move || {
        warp::reply::json(&serde_json::json!({
            "status": "online",
            "version": "0.1.0",
            "role": "witness"
        }))
    });

    // Route: GET /holdings
    let node_ref = node.clone();
    let holdings_route = warp::path("holdings").then(move || {
        let node = node_ref.clone();
        async move {
            let guard = node.read().await;
            warp::reply::json(&guard.archives)
        }
    });

    // Route: GET /fetch/loom_12345.loom
    // Serve the archives directory directly
    let fetch_route = warp::path("fetch").and(warp::fs::dir("archives"));

    let routes = status_route
        .or(holdings_route)
        .or(fetch_route);

    info!("🌍 Node listening on 0.0.0.0:{}", port);
    info!("   ├─ /status    (Heartbeat)");
    info!("   ├─ /holdings  (Inventory)");
    info!("   └─ /fetch/... (Download)");
    
    warp::serve(routes).run(([0, 0, 0, 0], port)).await;

    Ok(())
}

async fn sync_from_peer(peer_url: &str) -> Result<()> {
    info!("🛰️ Connecting to peer: {}", peer_url);
    
    // 1. Get Holdings
    let holdings_url = format!("{}/holdings", peer_url.trim_end_matches('/'));
    let records: Vec<ArchiveRecord> = reqwest::get(&holdings_url).await?.json().await?;
    
    info!("📄 Peer has {} archives.", records.len());
    
    // 2. Check what we have locally
    let local = scan_archives("archives")?;
    let local_filenames: HashSet<_> = local.iter().map(|r| r.filename.clone()).collect();
    
    // 3. Diff and Download
    let missing: Vec<_> = records.into_iter().filter(|r| !local_filenames.contains(&r.filename)).collect();
    
    if missing.is_empty() {
        info!("✅ You are fully synced with this peer.");
        return Ok(());
    }
    
    info!("📉 Found {} missing archives. Starting download...", missing.len());
    
    std::fs::create_dir_all("archives")?;

    for record in missing {
        let url = format!("{}/fetch/{}", peer_url.trim_end_matches('/'), record.filename);
        let target_path = PathBuf::from("archives").join(&record.filename);
        
        info!("⬇️ Downloading {} ({} bytes)...", record.filename, record.size_bytes);
        
        let mut response = reqwest::get(&url).await?;
        if !response.status().is_success() {
            warn!("❌ Failed to download {}: {:?}", record.filename, response.status());
            continue;
        }

        let mut file = std::fs::File::create(&target_path)?;
        while let Some(chunk) = response.chunk().await? {
            file.write_all(&chunk)?;
        }
        info!("✅ Saved {}", record.filename);
    }
    
    info!("🎉 Sync Complete!");
    Ok(())
}

fn scan_archives(path: &str) -> Result<Vec<ArchiveRecord>> {
    let mut records = Vec::new();
    let p = PathBuf::from(path);
    if !p.exists() { return Ok(records); }

    for entry in std::fs::read_dir(p)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = entry.metadata()?;
        
        if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            if name.starts_with("loom_") && name.ends_with(".loom") {
                // Parse "loom_123456789.loom"
                let ts_part = &name[5..name.len()-5];
                if let Ok(ts) = ts_part.parse::<u64>() {
                    records.push(ArchiveRecord {
                        filename: name.to_string(),
                        start_time: ts * 1_000_000, // Convert s to us
                        size_bytes: metadata.len(),
                    });
                }
            }
        }
    }
    // Sort by recent
    records.sort_by_key(|k| k.start_time);
    Ok(records)
}
