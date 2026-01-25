use std::collections::BTreeMap;
use std::path::Path;
use std::fs::File;
use std::io::BufWriter;
use fst::{Map, MapBuilder};
use anyhow::{Context, Result};
use crate::types::LoomID;

/// The IdentityDictionary is responsible for the Bidirectional mapping:
/// DID (String) <-> LoomID (u32)
/// 
/// It uses a "Frozen" strategy:
/// 1. Bulk load the history into a highly compressed FST (Read-Only).
/// 2. Store new, live identities in a BTreeMap (Read-Write).
/// 3. Periodically merge specific BTreeMap items into a new FST layer.
pub struct IdentityDictionary {
    /// The immutable, compressed archive on disk (Memory Mapped)
    /// This holds the millions of historical DIDs using tiny RAM.
    archive: Option<Map<memmap2::Mmap>>,
    
    /// The "Hot" map for recently seen DIDs that aren't in the archive yet.
    hot_map: BTreeMap<String, LoomID>,
    
    /// Reverse lookup (ID -> DID) for the hot map
    hot_reverse: BTreeMap<LoomID, String>,

    next_id: LoomID,
}

impl IdentityDictionary {
    pub fn new() -> Self {
        Self {
            archive: None,
            hot_map: BTreeMap::new(),
            hot_reverse: BTreeMap::new(),
            next_id: 1, // 0 is reserved/null
        }
    }

    /// Load the compressed archive from disk.
    /// This takes milliseconds even for huge files because it uses mmap.
    pub fn load_archive<P: AsRef<Path>>(&mut self, path: P) -> Result<()> {
        let file = File::open(path)?;
        let mmap = unsafe { memmap2::Mmap::map(&file)? };
        let map = Map::new(mmap).context("Failed to open FST map")?;
        
        // Find the highest ID in the archive so we don't overlap
        // (In a real implementation we'd store metadata about the max ID)
        self.archive = Some(map);
        Ok(())
    }

    /// Check if a DID exists (Read-Only). 
    /// This requires NO LOCKS for checking the archive and only a read lock for the map.
    pub fn lookup(&self, did: &str) -> Option<LoomID> {
        // 1. Check Hot Map (Recent)
        if let Some(&id) = self.hot_map.get(did) {
            return Some(id);
        }

        // 2. Check Archive (Historical)
        if let Some(ref map) = self.archive {
            if let Some(id) = map.get(did) {
                return Some(id as LoomID);
            }
        }
        None
    }

    /// Build a reverse index (ID -> DID) in memory.
    /// This is expensive (RAM + Time) but necessary for Rehydration.
    pub fn build_reverse_cache(&mut self) -> Result<()> {
        if let Some(ref map) = self.archive {
            let mut stream = map.stream();
            use fst::Streamer;
            while let Some((k, v)) = stream.next() {
                // v is the ID, k is the DID bytes
                self.hot_reverse.insert(v as u32, String::from_utf8(k.to_vec())?);
            }
        }
        Ok(())
    }

    /// Lookup a DID by ID (Reverse).
    /// WARNING: This is slow O(N) for the archive unless `build_reverse_lookup_cache` is called first.
    pub fn lookup_did(&self, id: LoomID) -> Option<String> {
        if let Some(did) = self.hot_reverse.get(&id) {
            return Some(did.clone());
        }
        // If not in hot, and we haven't built cache... it's just slow/missing.
        None 
    }

    /// Resolve a DID string to a LoomID.
    /// If it doesn't exist, create it (if `create` is true).
    pub fn resolve(&mut self, did: &str, create: bool) -> Option<LoomID> {
        // 1. Check Read-Only first (Optimization)
        if let Some(id) = self.lookup(did) {
            return Some(id);
        }

        // 3. Create if needed
        if create {
            let id = self.next_id;
            self.next_id += 1;
            
            // We clone the string here (RAM cost), but eventually 
            // this gets flushed to the compressed archive.
            self.hot_map.insert(did.to_string(), id);
            self.hot_reverse.insert(id, did.to_string());
            
            return Some(id);
        }

        None
    }

    /// Convert our hot map into a compressed FST file on disk on shutdown.
    /// This is the "Compacting" phase.
    /// USES ATOMIC WRITES: Writes to .tmp first, then renames.
    /// MERGE STRATEGY: Since we don't hydrate the full archive into RAM, we must stream
    /// the old archive and the new hot_map together to produce a complete new archive.
    pub fn compact<P: AsRef<Path>>(&mut self, output_path: P) -> Result<()> {
        let output_path = output_path.as_ref();
        // Create a temporary path (e.g. "identity.fst.tmp")
        let tmp_path = output_path.with_extension("fst.tmp");
        
        {
            let file = File::create(&tmp_path)?;
            let w = BufWriter::new(file);
            let mut build = MapBuilder::new(w)?;

            // We need to merge two sorted sources:
            // 1. The existing compressed FST (on disk/mmap)
            // 2. The new in-memory BTreeMap (hot_map)

            if let Some(ref map) = self.archive {
                let mut stream = map.stream();
                let mut hot_iter = self.hot_map.iter().peekable();
                use fst::Streamer; 

                // We must hold the current archive item because its stream borrows it
                let mut current_archive = stream.next().map(|(k, v)| (k.to_vec(), v));

                loop {
                    match (hot_iter.peek(), &current_archive) {
                        (Some((hot_did, hot_id)), Some((arch_bytes, arch_id))) => {
                            let hot_bytes = hot_did.as_bytes();
                            match arch_bytes.as_slice().cmp(hot_bytes) {
                                std::cmp::Ordering::Less => {
                                    // Archive is smaller (lexicographically), write it
                                    build.insert(arch_bytes, *arch_id)?;
                                    // Advance archive
                                    current_archive = stream.next().map(|(k, v)| (k.to_vec(), v));
                                },
                                std::cmp::Ordering::Greater => {
                                    // Hot map is smaller, write it
                                    build.insert(hot_bytes, **hot_id as u64)?;
                                    // Advance hot
                                    hot_iter.next();
                                },
                                std::cmp::Ordering::Equal => {
                                    // Same Key. Prefer Update (Hot Map).
                                    // This handles updates or just existing keys in hot map (if any).
                                    build.insert(hot_bytes, **hot_id as u64)?;
                                    
                                    // Advance BOTH
                                    hot_iter.next();
                                    current_archive = stream.next().map(|(k, v)| (k.to_vec(), v));
                                }
                            }
                        },
                        (Some((hot_did, hot_id)), None) => {
                            // Archive finished, drain hot map
                            build.insert(hot_did, **hot_id as u64)?;
                            hot_iter.next();
                        },
                        (None, Some((arch_bytes, arch_id))) => {
                            // Hot map finished, drain archive
                            build.insert(arch_bytes, *arch_id)?;
                            current_archive = stream.next().map(|(k, v)| (k.to_vec(), v));
                        },
                        (None, None) => break, // Both finished
                    }
                }
            } else {
                // First run or no archive exists: just dump hot map
                for (did, id) in &self.hot_map {
                    build.insert(did, *id as u64)?;
                }
            }

            build.finish()?;
        } // Drop file/writer here to ensure flush

        // Atomic Rename: This switches the pointer instantly. 
        // If we crash before this, the old file is untouched.
        std::fs::rename(&tmp_path, output_path)?;
        Ok(())
    }

    /// "Thaw" an existing FST on disk back into the Hot Map.
    /// This is crucial for resuming ingestion: it loads the "Frozen" IDs back into "Active" status,
    /// so we can append new ones without losing the old data or creating ID collisions.
    pub fn hydrate<P: AsRef<Path>>(&mut self, path: P) -> Result<usize> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(0);
        }

        let file = File::open(path)?;
        let mmap = unsafe { memmap2::Mmap::map(&file)? };
        let map = Map::new(mmap).context("Failed to open existing identity.fst for hydration")?;
        
        let mut count = 0;
        let mut stream = map.stream();
        
        use fst::Streamer; // Trait usually needed for next()
        
        while let Some((k, v)) = stream.next() {
            // FST keys are bytes, but we know they are UTF-8 DIDs
            let did = std::str::from_utf8(k)?.to_string();
            let id = v as LoomID;

            self.hot_map.insert(did.clone(), id);
            self.hot_reverse.insert(id, did);
            
            if id >= self.next_id {
                self.next_id = id + 1;
            }
            count += 1;
        }

        Ok(count)
    }

    /// Scan the archive to find the next available ID.
    /// This avoids loading the entire map into RAM (hydration) while ensuring ID safety.
    pub fn refresh_next_id(&mut self) -> Result<()> {
        if let Some(ref map) = self.archive {
            let mut stream = map.stream();
            use fst::Streamer;
            
            // We can iterate the whole stream to find the max value.
            // Since FST is sorted by Key, not Value, we must scan.
            // But this is much faster than BTreeMap insertions.
            let mut max_id: u64 = 0;
            while let Some((_, v)) = stream.next() {
                if v > max_id {
                    max_id = v;
                }
            }
            if max_id >= self.next_id as u64 {
                self.next_id = (max_id + 1) as u32;
            }
        }
        Ok(())
    }
}
