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
    pub fn compact<P: AsRef<Path>>(&mut self, output_path: P) -> Result<()> {
        let file = File::create(output_path)?;
        let w = BufWriter::new(file);
        let mut build = MapBuilder::new(w)?;

        // FST keys MUST be inserted in lexicographical order.
        // BTreeMap iterates in sorted order naturally, so this is perfect.
        for (did, id) in &self.hot_map {
            build.insert(did, *id as u64)?;
        }

        build.finish()?;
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
}
