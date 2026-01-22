use anyhow::Result;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use loom_core::types::LoomID;

/// The Loom File Header (Magic Bytes + Version)
const LOOM_MAGIC: &[u8] = b"LOOM";
const LOOM_VERSION: u16 = 1;

/// The structure of our .loom archive file
/// [HEADER: 16 bytes]
/// [BLOCK_1: Variable]
/// [BLOCK_2: Variable]
/// ...
pub struct Shuttle {
    current_file: Option<BufWriter<File>>,
    base_dir: PathBuf,
    current_path: PathBuf,
    bytes_written: u64,
    start_time: SystemTime,
}

impl Shuttle {
    pub fn new<P: AsRef<Path>>(base_dir: P) -> Result<Self> {
        let base_dir = base_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&base_dir)?;
        
        let mut shuttle = Self {
            current_file: None,
            base_dir,
            current_path: PathBuf::new(),
            bytes_written: 0,
            start_time: SystemTime::now(),
        };
        
        shuttle.rotate()?;
        Ok(shuttle)
    }

    /// Create a new archive file based on current timestamp
    fn rotate(&mut self) -> Result<()> {
        // Flush old file if exists
        if let Some(mut file) = self.current_file.take() {
            file.flush()?;
        }

        // Generate filename: 2026-01-22_14-30-00.loom
        let now = SystemTime::now();
        let since_epoch = now.duration_since(UNIX_EPOCH)?.as_secs();
        let name = format!("loom_{}.loom", since_epoch);
        let path = self.base_dir.join(name);
        
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .append(true)
            .open(&path)?;

        let mut writer = BufWriter::new(file);
        
        // Write Header
        writer.write_all(LOOM_MAGIC)?;
        writer.write_all(&LOOM_VERSION.to_be_bytes())?;
        writer.write_all(&[0u8; 10])?; // Reserved padding
        
        self.current_file = Some(writer);
        self.current_path = path;
        self.bytes_written = 16;
        self.start_time = now;
        
        Ok(())
    }

    /// Append a record to the archive
    /// [Timestamp u64] [LoomID u32] [Length u32] [Payload...]
    pub fn write_record(&mut self, id: LoomID, payload: &[u8]) -> Result<()> {
        // Retrieve writer
        let writer = self.current_file.as_mut().ok_or_else(|| anyhow::anyhow!("File not open"))?;

        // 1. Timestamp (Microseconds)
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_micros() as u64;
        writer.write_all(&ts.to_be_bytes())?;

        // 2. Identity ID
        // This is our compression magic. Instead of "did:plc:..." we write 4 bytes.
        writer.write_all(&id.to_be_bytes())?;

        // 3. Payload Length
        writer.write_all(&(payload.len() as u32).to_be_bytes())?;

        // 4. Payload (The Zstd compressed blob)
        writer.write_all(payload)?;

        self.bytes_written += 8 + 4 + 4 + payload.len() as u64;

        // Rotate if > 1GB (1_000_000_000 bytes)
        if self.bytes_written > 1_000_000_000 {
            self.rotate()?;
        }

        Ok(())
    }
}
