use std::path::{Path, PathBuf};
use std::fs;
use anyhow::{Result, Context};

pub struct DictionaryHelper {
    pub base_path: PathBuf,
}

impl DictionaryHelper {
    pub fn new<P: AsRef<Path>>(path: P) -> Self {
        Self {
            base_path: path.as_ref().to_path_buf(),
        }
    }

    /// Load the specified dictionary ID
    pub fn load(&self, id: u32) -> Result<Vec<u8>> {
        let path = self.base_path.join(format!("dict_{}.zstd", id));
        fs::read(&path).with_context(|| format!("Failed to read dictionary: {:?}", path))
    }

    /// Save a new dictionary
    pub fn save(&self, id: u32, data: &[u8]) -> Result<()> {
        if !self.base_path.exists() {
            fs::create_dir_all(&self.base_path)?;
        }
        let path = self.base_path.join(format!("dict_{}.zstd", id));
        fs::write(&path, data)?;
        Ok(())
    }

    /// Find the latest dictionary by ID (timestamp based IDs)
    pub fn get_latest_id(&self) -> u32 {
        let mut max_id = 0;
        if let Ok(entries) = fs::read_dir(&self.base_path) {
            for entry in entries.flatten() {
                if let Some(name) = entry.path().file_name().and_then(|s| s.to_str()) {
                    if name.starts_with("dict_") && name.ends_with(".zstd") {
                        let id_part = name.trim_start_matches("dict_").trim_end_matches(".zstd");
                        if let Ok(id) = id_part.parse::<u32>() {
                            if id > max_id {
                                max_id = id;
                            }
                        }
                    }
                }
            }
        }
        max_id
    }
}
