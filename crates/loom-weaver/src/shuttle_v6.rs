use anyhow::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};
use loom_core::archive::{
    LoomHeader, LoomFooter, IdentityTable, 
    LOOM_VERSION_V5, FLAG_HAS_IDENTITY_TABLE, crc32
};
use tokio::sync::mpsc;
use tracing::{info, error};

/// Operations sent to the writer thread
enum ShuttleOp {
    Write {
        timestamp: u64,
        payload: Vec<u8>,
        /// DIDs contained in this batch
        dids_in_batch: Vec<String>,
    },
    Flush,
    SetDictionary(u32),
    Shutdown,
}

/// A v6 archive writer with per-archive local identity tables
/// 
/// This shuttle:
/// 1. Assigns local IDs (0, 1, 2...) to DIDs within each archive
/// 2. Maintains a per-file HashMap<String, u32> for DID → local ID
/// 3. Writes the identity table + footer when rotating/closing
/// 4. Produces self-contained portable archives with NO external dependencies
/// 
/// Key difference from v5: No global identity.fst needed at all!
pub struct ShuttleV6 {
    tx: mpsc::UnboundedSender<ShuttleOp>,
    handle: Option<thread::JoinHandle<()>>,
}

impl ShuttleV6 {
    pub fn new<P: AsRef<Path>>(
        base_dir: P, 
        initial_dict_id: u32,
    ) -> Result<Self> {
        let base_dir = base_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&base_dir)?;
        
        let (tx, mut rx) = mpsc::unbounded_channel::<ShuttleOp>();
        
        let handle = thread::Builder::new()
            .name("loom-v6-writer".into())
            .spawn(move || {
                tokio_uring::start(async move {
                    info!("🚀 Loom v6 Writer Started (Local Identity Tables)");
                    
                    let mut current_file: Option<tokio_uring::fs::File> = None;
                    let mut current_path: Option<PathBuf> = None;
                    let mut file_offset_bytes = 0u64;
                    let mut start_time = SystemTime::now();
                    let mut current_dict_id = initial_dict_id;
                    
                    // Per-archive local ID assignment
                    let mut did_to_id: HashMap<String, u32> = HashMap::new();
                    let mut next_local_id: u32 = 0;

                    while let Some(op) = rx.recv().await {
                        match op {
                            ShuttleOp::Shutdown => {
                                if let (Some(f), Some(path)) = (current_file.take(), current_path.take()) {
                                    finalize_file(f, path, file_offset_bytes, &did_to_id).await;
                                }
                                break;
                            },
                            ShuttleOp::SetDictionary(new_id) => {
                                if new_id != current_dict_id {
                                    info!("🔄 Switching to Dictionary ID: {}", new_id);
                                    current_dict_id = new_id;
                                    if let (Some(f), Some(path)) = (current_file.take(), current_path.take()) {
                                        finalize_file(f, path, file_offset_bytes, &did_to_id).await;
                                        did_to_id.clear();
                                        next_local_id = 0;
                                    }
                                }
                            },
                            ShuttleOp::Flush => {
                                if let Some(file) = current_file.as_ref() {
                                    let _ = file.sync_all().await;
                                }
                            },
                            ShuttleOp::Write { timestamp, payload, dids_in_batch } => {
                                // Register any new DIDs
                                for did in &dids_in_batch {
                                    if !did_to_id.contains_key(did) {
                                        did_to_id.insert(did.clone(), next_local_id);
                                        next_local_id += 1;
                                    }
                                }
                                
                                // Check rotation (time-based: 15 minutes)
                                let should_rotate = current_file.is_none() || 
                                    start_time.elapsed().map(|d| d.as_secs() > 900).unwrap_or(false);
                                
                                if should_rotate {
                                    // Finalize current file
                                    if let (Some(f), Some(path)) = (current_file.take(), current_path.take()) {
                                        finalize_file(f, path, file_offset_bytes, &did_to_id).await;
                                        // Reset for new file
                                        did_to_id.clear();
                                        next_local_id = 0;
                                        
                                        // Re-register DIDs from current batch in new file
                                        for did in &dids_in_batch {
                                            if !did_to_id.contains_key(did) {
                                                did_to_id.insert(did.clone(), next_local_id);
                                                next_local_id += 1;
                                            }
                                        }
                                    }

                                    let now_sec = SystemTime::now()
                                        .duration_since(UNIX_EPOCH)
                                        .unwrap_or_default()
                                        .as_secs();
                                    
                                    let name = format!("loom_{}.loom", now_sec);
                                    let path = base_dir.join(&name);
                                    
                                    match tokio_uring::fs::File::create(&path).await {
                                        Ok(f) => {
                                            let header = LoomHeader {
                                                version: LOOM_VERSION_V5,
                                                flags: FLAG_HAS_IDENTITY_TABLE,
                                                dict_id: current_dict_id,
                                            };
                                            let mut header_buf = Vec::with_capacity(16);
                                            if let Err(e) = header.write(&mut header_buf) {
                                                error!("Failed to serialize header: {}", e);
                                                continue;
                                            }
                                            
                                            if let Err(e) = f.write_at(header_buf, 0).submit().await.0 {
                                                error!("Failed to write header: {}", e);
                                                continue;
                                            }

                                            info!("📄 Rotated to: {:?} (v5, Dict: {})", path, current_dict_id);
                                            current_file = Some(f);
                                            current_path = Some(path);
                                            file_offset_bytes = 16;
                                            start_time = SystemTime::now();
                                        },
                                        Err(e) => {
                                            error!("❌ Failed to create file: {}", e);
                                            continue;
                                        }
                                    }
                                }
                                
                                if let Some(file) = current_file.as_ref() {
                                    // Write shuttle: [Time 8] + [BatchID 4] + [Len 4] + [Payload N]
                                    // BatchID is now just a sequence number
                                    let total_len = 16 + payload.len();
                                    let mut buf = Vec::with_capacity(total_len);
                                    buf.extend_from_slice(&timestamp.to_be_bytes());
                                    buf.extend_from_slice(&0u32.to_be_bytes()); // batch_id placeholder
                                    buf.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                                    buf.extend_from_slice(&payload);
                                    
                                    match file.write_at(buf, file_offset_bytes).submit().await.0 {
                                        Ok(_) => {
                                            file_offset_bytes += total_len as u64;
                                        },
                                        Err(e) => {
                                            error!("❌ Failed to write shuttle: {}", e);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    
                    if let (Some(f), Some(path)) = (current_file.take(), current_path.take()) {
                        finalize_file(f, path, file_offset_bytes, &did_to_id).await;
                    }
                    info!("🛑 Loom v6 Writer Stopped");
                });
            })?;
        
        Ok(Self { 
            tx, 
            handle: Some(handle) 
        })
    }

    /// Write a compressed batch with DIDs
    pub fn write_batch(
        &self,
        payload: &[u8],
        dids_in_batch: Vec<String>,
        ts: u64,
    ) -> Result<()> {
        let op = ShuttleOp::Write {
            timestamp: ts,
            payload: payload.to_vec(),
            dids_in_batch,
        };

        self.tx.send(op).map_err(|_| anyhow::anyhow!("Writer thread disconnected"))?;
        Ok(())
    }

    pub fn set_dictionary(&self, dict_id: u32) {
        self.tx.send(ShuttleOp::SetDictionary(dict_id)).ok();
    }

    pub fn flush(&self) -> Result<()> {
        self.tx.send(ShuttleOp::Flush).ok();
        Ok(())
    }
    
    pub fn shutdown(mut self) -> Result<()> {
        // Send shutdown signal
        self.tx.send(ShuttleOp::Shutdown).ok();
        
        // Wait for the writer thread to finish
        if let Some(handle) = self.handle.take() {
            handle.join().map_err(|_| anyhow::anyhow!("Writer thread panicked"))?;
        }
        Ok(())
    }
}

/// Finalize a file by writing the identity table and footer
async fn finalize_file(
    file: tokio_uring::fs::File,
    path: PathBuf,
    shuttles_end_offset: u64,
    did_to_id: &HashMap<String, u32>,
) {
    let identity_count = did_to_id.len();
    
    if identity_count == 0 {
        let _ = file.sync_all().await;
        let _ = file.close().await;
        info!("✅ Finalized {:?} (empty, no identity table)", path.file_name().unwrap_or_default());
        return;
    }
    
    // Build identity table from our local map
    let mut table = IdentityTable::new();
    for (did, &id) in did_to_id {
        table.insert(id, did.clone());
    }
    
    // Compress
    let compressed = match table.compress() {
        Ok(c) => c,
        Err(e) => {
            error!("Failed to compress identity table: {}", e);
            let _ = file.sync_all().await;
            let _ = file.close().await;
            return;
        }
    };
    
    let checksum = crc32(&compressed);
    
    // Write identity table
    let identity_table_offset = shuttles_end_offset;
    let (res, _) = file.write_all_at(compressed.clone(), identity_table_offset).await;
    if let Err(e) = res {
        error!("Failed to write identity table: {}", e);
        let _ = file.close().await;
        return;
    }
    
    // Write footer
    let footer = LoomFooter {
        identity_table_offset,
        identity_table_len: compressed.len() as u32,
        checksum,
    };
    let mut footer_buf = Vec::with_capacity(16);
    if let Err(e) = footer.write(&mut footer_buf) {
        error!("Failed to serialize footer: {}", e);
        let _ = file.close().await;
        return;
    }
    
    let footer_offset = identity_table_offset + compressed.len() as u64;
    let (res, _) = file.write_all_at(footer_buf, footer_offset).await;
    if let Err(e) = res {
        error!("Failed to write footer: {}", e);
        let _ = file.close().await;
        return;
    }
    
    let _ = file.sync_all().await;
    let _ = file.close().await;
    
    let compressed_kb = compressed.len() as f64 / 1024.0;
    info!(
        "✅ Finalized {:?} - {} identities ({:.1} KB compressed)", 
        path.file_name().unwrap_or_default(),
        identity_count,
        compressed_kb
    );
}
