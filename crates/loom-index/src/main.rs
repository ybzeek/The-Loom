use anyhow::Result;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};
use warp::Filter;
use tracing::{info, warn};

mod engine;
use engine::LoomIndex;

// The Registry: Map of "Time Range" -> "List of Nodes"
// For MVP, we Map "Epoch Hour" -> "Nodes"
// Key: u64 (Unix Timestamp Hour), Value: Vec<NodeInfo>
type IndexMap = Arc<DashMap<u64, Vec<NodeInfo>>>;
type GlobalIndex = Arc<RwLock<LoomIndex>>;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct NodeInfo {
    id: String,
    url: String, // e.g., "http://1.2.3.4:3030"
    last_seen: u64, // Heartbeat timestamp
}

#[derive(Serialize, Deserialize, Debug)]
struct AnnounceRequest {
    id: String,
    url: String,
    // List of Start Times (Seconds) that this node holds
    holdings: Vec<u64>, 
}

#[derive(Serialize, Deserialize, Debug)]
struct IngestRequest {
    file_path: String,
}

#[derive(Serialize, Deserialize, Debug)]
struct SearchQuery {
    q: String, // e.g., "tag:cats", "lang:en"
}

#[derive(Serialize, Deserialize, Debug)]
struct LocateQuery {
    from: Option<u64>,
    to: Option<u64>,
}

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::var("RUST_LOG").is_err() {
        std::env::set_var("RUST_LOG", "info");
    }
    tracing_subscriber::fmt::init();

    info!("🗂️ loom-index: The Catalogue is opening...");
    
    let db: IndexMap = Arc::new(DashMap::new());
    
    // Try to open persistent index, fall back to in-memory
    let index: GlobalIndex = match LoomIndex::open("index_data") {
        Ok(idx) => {
            info!("📂 Loaded persistent index from index_data/");
            Arc::new(RwLock::new(idx))
        }
        Err(e) => {
            warn!("Could not open persistent index: {}. Starting fresh.", e);
            Arc::new(RwLock::new(LoomIndex::new()))
        }
    };

    // 1. Announce Route (Witness Nodes register here)
    // POST /announce { id: "...", url: "...", holdings: [1769130000, ...] }
    let db_ref = db.clone();
    let announce_route = warp::post()
        .and(warp::path("announce"))
        .and(warp::body::json())
        .map(move |req: AnnounceRequest| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap().as_secs();

            info!("📡 Node {} checking in with {} archives.", req.id, req.holdings.len());

            let node = NodeInfo {
                id: req.id.clone(),
                url: req.url,
                last_seen: now,
            };

            // Indexing Logic:
            // For each holding in the request, add this Node to the list for that timestamp
            for start_time in req.holdings {
                // We bucket by "start time" which is unique enough for Loom files
                // Using entry API for concurrency safety
                let mut nodes = db_ref.entry(start_time).or_insert(Vec::new());
                
                // Update or Add
                if let Some(pos) = nodes.iter().position(|n| n.id == req.id) {
                    nodes[pos] = node.clone();
                } else {
                    nodes.push(node.clone());
                }
            }

            warp::reply::json(&serde_json::json!({ "status": "registered", "ttl": 60 }))
        });

    // 2. Query Route (Clients look for data here)
    // GET /locate/:timestamp - exact match
    // GET /locate?from=X&to=Y - range query
    let db_ref2 = db.clone();
    let locate_exact_route = warp::get()
        .and(warp::path("locate"))
        .and(warp::path::param::<u64>())
        .map(move |scan_ts: u64| {
            if let Some(nodes) = db_ref2.get(&scan_ts) {
                warp::reply::json(&nodes.value().clone())
            } else {
                warp::reply::json(&Vec::<NodeInfo>::new())
            }
        });
    
    // Range query: GET /locate?from=1769300000&to=1769400000
    let db_ref2b = db.clone();
    let locate_range_route = warp::get()
        .and(warp::path("locate"))
        .and(warp::path::end())
        .and(warp::query::<LocateQuery>())
        .map(move |q: LocateQuery| {
            let from = q.from.unwrap_or(0);
            let to = q.to.unwrap_or(u64::MAX);
            
            let mut results: Vec<(u64, Vec<NodeInfo>)> = Vec::new();
            for entry in db_ref2b.iter() {
                let ts = *entry.key();
                if ts >= from && ts <= to {
                    results.push((ts, entry.value().clone()));
                }
            }
            results.sort_by_key(|(ts, _)| *ts);
            
            warp::reply::json(&serde_json::json!({
                "range": { "from": from, "to": to },
                "results": results.iter().map(|(ts, nodes)| {
                    serde_json::json!({ "timestamp": ts, "nodes": nodes })
                }).collect::<Vec<_>>()
            }))
        });

    // 3. Ingest Route
    // POST /ingest { file_path: "/path/to.loom" }
    let index_ref = index.clone();
    let ingest_route = warp::post()
        .and(warp::path("ingest"))
        .and(warp::body::json())
        .map(move |req: IngestRequest| {
             let mut idx = index_ref.write().unwrap();
             info!("📥 Indexing File: {}", req.file_path);
             match idx.ingest_file(&req.file_path) {
                 Ok(count) => {
                     // Flush after each ingest
                     if let Err(e) = idx.flush() {
                         warn!("Failed to flush index: {}", e);
                     }
                     warp::reply::json(&serde_json::json!({
                         "status": "ok",
                         "blocks_indexed": count,
                         "stats": idx.stats()
                     }))
                 }
                 Err(e) => {
                     warn!("Failed to index: {}", e);
                     warp::reply::json(&serde_json::json!({
                         "status": "error",
                         "error": e.to_string()
                     }))
                 }
             }
        });

    // 4. Search Route
    // GET /search?q=tag:cats
    let index_ref2 = index.clone();
    let search_route = warp::get()
        .and(warp::path("search"))
        .and(warp::query::<SearchQuery>())
        .map(move |q: SearchQuery| {
             let idx = index_ref2.read().unwrap();
             let terms: Vec<&str> = q.q.split_whitespace().collect();
             
             let mut result = roaring::RoaringBitmap::new();
             let mut first = true;
             
             for term in terms {
                 if let Some(bm) = idx.postings.get(term) {
                     if first {
                         result = bm.clone();
                         first = false;
                     } else {
                         result &= bm; // AND query
                     }
                 } else {
                     if first { 
                         result = roaring::RoaringBitmap::new();
                         first = false; 
                     } else {
                         result = roaring::RoaringBitmap::new();
                     }
                 }
             }
             
            // Return list of LoomIDs (User IDs)
            let ids: Vec<u32> = result.iter().take(100).collect(); // Limit 100
            let total = result.len();
            warp::reply::json(&serde_json::json!({
                "matches": total,
                "sample_ids": ids
            }))
        });

    // 5. Stats Route
    let index_ref3 = index.clone();
    let stats_route = warp::get()
        .and(warp::path("stats"))
        .map(move || {
            let idx = index_ref3.read().unwrap();
            warp::reply::json(&idx.stats())
        });

    // 6. Status Route
    let db_ref3 = db.clone();
    let index_ref4 = index.clone();
    let status_route = warp::get().and(warp::path("status")).map(move || {
        let idx = index_ref4.read().unwrap();
        let stats = idx.stats();
        warp::reply::json(&serde_json::json!({
            "status": "online",
            "indexed_epochs": db_ref3.len(),
            "role": "index",
            "index_stats": stats
        }))
    });

    let routes = announce_route
        .or(locate_exact_route)
        .or(locate_range_route)
        .or(status_route)
        .or(stats_route)
        .or(ingest_route)
        .or(search_route);

    info!("🌍 Index listening on 0.0.0.0:8000");
    warp::serve(routes).run(([0, 0, 0, 0], 8000)).await;

    Ok(())
}
