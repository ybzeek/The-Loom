use anyhow::Result;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};
use loom_core::types::LoomID;
use tokio::sync::mpsc;
use tracing::{info, error};

/// The Loom File Header (Magic Bytes + Version)
const LOOM_MAGIC: &[u8] = b"LOOM";
const LOOM_VERSION: u16 = 2; // Bumped for Dict ID Support

enum ShuttleOp {
    Write {
        timestamp: u64,
        id: u32,
        payload: Vec<u8> 
    },
    Flush,
    SetDictionary(u32),
}

/// A frontend for the io_uring writer backend
pub struct Shuttle {
    tx: mpsc::UnboundedSender<ShuttleOp>,
    _handle: thread::JoinHandle<()>,
}

impl Shuttle {
    pub fn new<P: AsRef<Path>>(base_dir: P, initial_dict_id: u32) -> Result<Self> {
        let base_dir = base_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&base_dir)?;
        
        let (tx, mut rx) = mpsc::unbounded_channel::<ShuttleOp>();
        
        // Spawn the specialized io_uring thread
        let handle = thread::Builder::new()
            .name("loom-uring-writer".into())
            .spawn(move || {
                // This starts a dedicated single-threaded Runtime for io_uring
                tokio_uring::start(async move {
                    info!("🚀 Loom io_uring Writer Started");
                    
                    let mut current_file: Option<tokio_uring::fs::File> = None;
                    let mut file_offset_bytes = 0u64;
                    let mut start_time = SystemTime::now();
                    let mut current_dict_id = initial_dict_id;

                    while let Some(op) = rx.recv().await {
                        match op {
                            ShuttleOp::SetDictionary(new_id) => {
                                if new_id != current_dict_id {
                                    info!("🔄 Switching to Dictionary ID: {}", new_id);
                                    current_dict_id = new_id;
                                    // Force rotation on next write
                                    if let Some(f) = current_file.take() {
                                        let _ = f.close().await;
                                    }
                                }
                            },
                            ShuttleOp::Write { timestamp, id, payload } => {
                                // Rotation Logic
                                let elapsed = start_time.elapsed().unwrap_or_default();
                                let should_rotate = current_file.is_none() 
                                    || file_offset_bytes > 2 * 1024 * 1024 * 1024 // 2GB
                                    || elapsed.as_secs() > 15 * 60; // 15 mins

                                if should_rotate {
                                    // Close old file (Drop does it)
                                    if let Some(f) = current_file.take() {
                                        let _ = f.close().await;
                                    }

                                    let now_sec = SystemTime::now()
                                        .duration_since(UNIX_EPOCH)
                                        .unwrap_or_default()
                                        .as_secs();
                                    
                                    let name = format!("loom_{}.loom", now_sec);
                                    let path = base_dir.join(name);
                                    
                                    match tokio_uring::fs::File::create(&path).await {
                                        Ok(f) => {
                                            // Write Header v2: [MAGIC 4] [VER 2] [DICT_ID 4] [PAD 6]
                                            let mut header = Vec::with_capacity(16);
                                            header.extend_from_slice(LOOM_MAGIC);
                                            header.extend_from_slice(&LOOM_VERSION.to_be_bytes());
                                            header.extend_from_slice(&current_dict_id.to_be_bytes()); // Dict ID
                                            header.extend_from_slice(&[0u8; 6]); // Padding
                                            
                                            // io_uring write
                                            if let Err(e) = f.write_at(header, 0).submit().await.0 {
                                                error!("Failed to write header: {}", e);
                                                continue;
                                            }

                                            info!("📄 Rotated to: {:?} (Dict: {})", path, current_dict_id);
                                            current_file = Some(f);
                                            file_offset_bytes = 16;
                                            start_time = SystemTime::now();
                                        },
                                        Err(e) => {
                                            error!("❌ Failed to create file: {}", e);
                                            continue; // Drop packet
                                        }
                                    }
                                }
                                
                                if let Some(file) = current_file.as_ref() {
                                    // Combine parts for a single submission to reduce syscall overhead
                                    // [Time 8] + [ID 4] + [Len 4] + [Payload N]
                                    let total_len = 16 + payload.len();
                                    let mut buf = Vec::with_capacity(total_len);
                                    buf.extend_from_slice(&timestamp.to_be_bytes());
                                    buf.extend_from_slice(&id.to_be_bytes());
                                    buf.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                                    buf.extend_from_slice(&payload);
                                    
                                    // Fire and Forget (mostly)
                                    // We pass ownership of buf to the kernel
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
                    
                    // Cleanup on shutdown
                    if let Some(f) = current_file.take() {
                        let _ = f.sync_all().await;
                        let _ = f.close().await;
                    }
                    info!("🛑 Loom io_uring Writer Stopped");
                });
            })?;
        
        Ok(Self { 
            tx, 
            _handle: handle 
        })
    }

    /// Update dictionary ID (Forces rotation)
    pub fn set_dictionary(&mut self, dict_id: u32) {
        self.tx.send(ShuttleOp::SetDictionary(dict_id)).ok();
    }

    /// Non-blocking send to the IoUring thread
    pub fn write_record(&mut self, id: LoomID, payload: &[u8], ts: Option<u64>) -> Result<()> {
        let timestamp = ts.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or(std::time::Duration::ZERO)
                .as_micros() as u64
        });

        // We must clone the payload to send ownership to the other thread. 
        // This memory copy is cheap (~256KB) compared to the blocking IO wait we are avoiding (ms).
        let op = ShuttleOp::Write {
            timestamp,
            id,
            payload: payload.to_vec()
        };

        self.tx.send(op).map_err(|_| anyhow::anyhow!("Writer thread disconnected"))?;
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        self.tx.send(ShuttleOp::Flush).ok();
        Ok(())
    }
}
