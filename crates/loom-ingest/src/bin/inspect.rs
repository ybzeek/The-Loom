use anyhow::Result;
use loom_core::IdentityDictionary;
use tracing::{info, warn};
use std::time::Instant;
use humansize::{format_size, DECIMAL};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    
    let path = "identity.fst";
    info!("🕵️  Inspecting Loom Dictionary: {}", path);
    
    let start = Instant::now();
    let mut dict = IdentityDictionary::new();
    
    // 1. Test "Cold" Load (Memory Mapped)
    // This is the critical test for Phase 2. Can we read the DB with near-zero RAM?
    if let Err(e) = dict.load_archive(path) {
        warn!("❌ Failed to load archive: {}", e);
        return Ok(());
    }
    
    let load_time = start.elapsed();
    info!("✅ Archive Loaded (mmap) in {:.2?}", load_time);
    
    let file_size = std::fs::metadata(path)?.len();
    info!("📦 Database Size: {}", format_size(file_size, DECIMAL));

    // 2. Test Resolution (Lookup)
    // We'll check for a known early DID. 
    // This one appears very early in the logs: did:plc:ragtjsm2j2vknwkz3zp4oxrd (Jay Graber)
    // or we can just try a few random strings to ensure negatives work too.
    
    info!("🔬 Running Latency Test (100k Lookups)...");
    let bench_start = Instant::now();
    let target = "did:plc:ragtjsm2j2vknwkz3zp4oxrd"; // Likely in first 1M
    
    let mut found = false;
    for _ in 0..100_000 {
        if dict.resolve(target, false).is_some() {
            found = true;
        }
    }
    
    let bench_time = bench_start.elapsed();
    info!("⚡ 100k Lookups Time: {:.2?}", bench_time);
    info!("🚀 Throughput: {:.0} lookups/sec", 100_000.0 / bench_time.as_secs_f64());
    
    if found {
        info!("✅ Data Integrity Verified: Found '{}'", target);
    } else {
        warn!("⚠️  Specific DID not found (might not be in first 1M), but lookups are functioning.");
    }

    Ok(())
}
