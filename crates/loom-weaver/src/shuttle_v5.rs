use anyhow::Result;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};
use loom_core::types::LoomID;
use loom_core::dictionary::IdentityDictionary;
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
        batch_id: u32,
        payload: Vec<u8>,
        /// IDs contained in this batch (extracted during compression)
        ids_in_batch: Vec<u32>,
    },
    Flush,
    SetDictionary(u32),
    Shutdown,
}

/// A v5-capable archive writer with embedded identity tables
/// 
/// This shuttle:
/// 1. Tracks all IDs seen during the file's lifetime
/// 2. Queries the identity dictionary at finalization to get DIDs
/// 3. Writes the identity table + footer when rotating/closing
/// 4. Produces self-contained portable archives
pub struct ShuttleV5 {
    tx: mpsc::UnboundedSender<ShuttleOp>,
    handle: Option<thread::JoinHandle<()>>,
}

impl ShuttleV5 {
    pub fn new<P: AsRef<Path>>(
        base_dir: P, 
        initial_dict_id: u32,
        dictionary: Arc<RwLock<IdentityDictionary>>,
    ) -> Result<Self> {
        let base_dir = base_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&base_dir)?;
        
        let (tx, mut rx) = mpsc::unbounded_channel::<ShuttleOp>();
        
        let handle = thread::Builder::new()
            .name("loom-v5-writer".into())
            .spawn(move || {
                tokio_uring::start(async move {
                    info!("🚀 Loom v5 Writer Started (Self-Contained Archives)");
                    
                    let mut current_file: Option<tokio_uring::fs::File> = None;
                    let mut current_path: Option<PathBuf> = None;
                    let mut file_offset_bytes = 0u64;
                    let mut start_time = SystemTime::now();
                    let mut current_dict_id = initial_dict_id;
                    
                    // Track IDs seen in current file
                    let mut seen_ids: HashSet<u32> = HashSet::new();

                    while let Some(op) = rx.recv().await {
                        match op {
                            ShuttleOp::Shutdown => {
                                if let (Some(f), Some(path)) = (current_file.take(), current_path.take()) {
                                    finalize_file(f, path, file_offset_bytes, &seen_ids, &dictionary).await;
                                }
                                break;
                            },
                            ShuttleOp::SetDictionary(new_id) => {
                                if new_id != current_dict_id {
                                    info!("🔄 Switching to Dictionary ID: {}", new_id);
                                    current_dict_id = new_id;
                                    if let (Some(f), Some(path)) = (current_file.take(), current_path.take()) {
                                        finalize_file(f, path, file_offset_bytes, &seen_ids, &dictionary).await;
                                        seen_ids.clear();
                                    }
                                }
                            },
                            ShuttleOp::Write { timestamp, batch_id, payload, ids_in_batch } => {
                                // Track all IDs
                                for id in ids_in_batch {
                                    seen_ids.insert(id);
                                }
                                
                                // Rotation check
                                let elapsed = start_time.elapsed().unwrap_or_default();
                                let should_rotate = current_file.is_none() 
                                    || file_offset_bytes > 2 * 1024 * 1024 * 1024 // 2GB
                                    || elapsed.as_secs() > 15 * 60; // 15 mins

                                if should_rotate {
                                    if let (Some(f), Some(path)) = (current_file.take(), current_path.take()) {
                                        finalize_file(f, path, file_offset_bytes, &seen_ids, &dictionary).await;
                                        seen_ids.clear();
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
                                    let total_len = 16 + payload.len();
                                    let mut buf = Vec::with_capacity(total_len);
                                    buf.extend_from_slice(&timestamp.to_be_bytes());
                                    buf.extend_from_slice(&batch_id.to_be_bytes());
                                    buf.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                                    buf.extend_from_slice(&payload);
                                    
                                    let (res, _) = file.write_all_at(buf, file_offset_bytes).await;
                                    match res {
                                        Ok(_) => {
                                            file_offset_bytes += total_len as u64;
                                        }
                                        Err(e) => {
                                            error!("❌ Write Error: {}", e);
                                        }
                                    }
                                }
                            },
                            ShuttleOp::Flush => {
                                if let Some(file) = current_file.as_ref() {
                                    let _ = file.sync_all().await;
                                }
                            }
                        }
                    }
                    
                    if let (Some(f), Some(path)) = (current_file.take(), current_path.take()) {
                        finalize_file(f, path, file_offset_bytes, &seen_ids, &dictionary).await;
                    }
                    info!("🛑 Loom v5 Writer Stopped");
                });
            })?;
        
        Ok(Self { 
            tx, 
            handle: Some(handle) 
        })
    }

    /// Write a compressed batch with tracked IDs
    pub fn write_batch(
        &self,
        batch_id: u32,
        payload: &[u8],
        ids_in_batch: Vec<u32>,
        ts: u64,
    ) -> Result<()> {
        let op = ShuttleOp::Write {
            timestamp: ts,
            batch_id,
            payload: payload.to_vec(),
            ids_in_batch,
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
    seen_ids: &HashSet<u32>,
    dictionary: &Arc<RwLock<IdentityDictionary>>,
) {
    let identity_count = seen_ids.len();
    
    if identity_count == 0 {
        let _ = file.sync_all().await;
        let _ = file.close().await;
        info!("✅ Finalized {:?} (empty, no identity table)", path.file_name().unwrap_or_default());
        return;
    }
    
    // Build identity table by querying the dictionary
    let mut table = IdentityTable::new();
    {
        let dict_guard = match dictionary.read() {
            Ok(g) => g,
            Err(e) => {
                error!("Failed to acquire dictionary lock: {}", e);
                let _ = file.sync_all().await;
                let _ = file.close().await;
                return;
            }
        };
        
        for &id in seen_ids {
            if let Some(did) = dict_guard.lookup_did(id) {
                table.insert(id, did);
            } else {
                // ID not found in dictionary - this shouldn't happen
                // but we handle it gracefully
                table.insert(id, format!("unknown:{}", id));
            }
        }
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
