use roaring::RoaringBitmap;
use std::collections::HashMap;
use std::path::Path;
use loom_core::lbf::{RecordType, LbfReader};
use loom_core::compression::DictionaryHelper;
use std::fs;
use tracing::{info, warn};
use serde::Serialize;

/// Statistics about the index
#[derive(Debug, Serialize)]
pub struct IndexStats {
    pub total_terms: usize,
    pub total_entries: u64,
    pub lang_terms: usize,
    pub tag_terms: usize,
    pub indexed_files: usize,
}

/// The structure holding our inverted indices
/// We map a "Term" (e.g., "tag:#cats", "lang:en") to a Bitmap of User IDs (LoomID is u32)
pub struct LoomIndex {
    // Map "field:value" -> Bitmap of LoomIDs (in-memory cache)
    pub postings: HashMap<String, RoaringBitmap>,
    // Persistent storage
    db: Option<sled::Db>,
    // Track which files have been indexed
    indexed_files: std::collections::HashSet<String>,
}

impl Default for LoomIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl LoomIndex {
    pub fn new() -> Self {
        Self {
            postings: HashMap::new(),
            db: None,
            indexed_files: std::collections::HashSet::new(),
        }
    }
    
    /// Open or create a persistent index at the given path
    pub fn open<P: AsRef<Path>>(path: P) -> anyhow::Result<Self> {
        let db = sled::open(path.as_ref())?;
        let mut index = Self {
            postings: HashMap::new(),
            db: Some(db.clone()),
            indexed_files: std::collections::HashSet::new(),
        };
        
        // Load existing postings from disk
        let postings_tree = db.open_tree("postings")?;
        for item in postings_tree.iter() {
            let (key, value) = item?;
            let term = String::from_utf8(key.to_vec())?;
            let bitmap = RoaringBitmap::deserialize_from(&value[..])?;
            index.postings.insert(term, bitmap);
        }
        
        // Load indexed files list
        let meta_tree = db.open_tree("meta")?;
        if let Some(files_data) = meta_tree.get("indexed_files")? {
            let files: Vec<String> = serde_json::from_slice(&files_data)?;
            index.indexed_files = files.into_iter().collect();
        }
        
        info!("Loaded {} terms from persistent index", index.postings.len());
        info!("Previously indexed {} files", index.indexed_files.len());
        
        Ok(index)
    }
    
    /// Persist current state to disk
    pub fn flush(&self) -> anyhow::Result<()> {
        if let Some(db) = &self.db {
            let postings_tree = db.open_tree("postings")?;
            
            for (term, bitmap) in &self.postings {
                let mut buf = Vec::new();
                bitmap.serialize_into(&mut buf)?;
                postings_tree.insert(term.as_bytes(), buf)?;
            }
            
            // Save indexed files list
            let meta_tree = db.open_tree("meta")?;
            let files: Vec<&String> = self.indexed_files.iter().collect();
            meta_tree.insert("indexed_files", serde_json::to_vec(&files)?)?;
            
            db.flush()?;
            info!("Flushed {} terms to disk", self.postings.len());
        }
        Ok(())
    }

    /// Add a user to a specific term
    pub fn add_term(&mut self, term: &str, user_id: u32) {
        self.postings
            .entry(term.to_string())
            .or_insert_with(RoaringBitmap::new)
            .insert(user_id);
    }
    
    /// Check if a file has already been indexed
    pub fn is_indexed(&self, filename: &str) -> bool {
        self.indexed_files.contains(filename)
    }
    
    /// Mark a file as indexed
    pub fn mark_indexed(&mut self, filename: &str) {
        self.indexed_files.insert(filename.to_string());
    }
    
    /// Get stats about the index
    pub fn stats(&self) -> IndexStats {
        let mut total_entries = 0u64;
        let mut lang_terms = 0;
        let mut tag_terms = 0;
        
        for (term, bitmap) in &self.postings {
            total_entries += bitmap.len();
            if term.starts_with("lang:") {
                lang_terms += 1;
            } else if term.starts_with("tag:") {
                tag_terms += 1;
            }
        }
        
        IndexStats {
            total_terms: self.postings.len(),
            total_entries,
            lang_terms,
            tag_terms,
            indexed_files: self.indexed_files.len(),
        }
    }
    
    /// Process a LBF file and build indices
    pub fn ingest_file<P: AsRef<Path>>(&mut self, path: P) -> anyhow::Result<usize> {
        let path_ref = path.as_ref();
        let filename = path_ref.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();
            
        // Skip if already indexed
        if self.is_indexed(&filename) {
            info!("Skipping already indexed file: {}", filename);
            return Ok(0);
        }
        
        let content = fs::read(path_ref)?;
        if content.len() < 16 { return Ok(0); }
        
        // Header: [MAGIC(4)][VER(2)][DICT_ID(4)][PAD(6)]
        if &content[0..4] != b"LOOM" {
             return Err(anyhow::anyhow!("Invalid Magic Bytes"));
        }
        
        let dict_id = u32::from_be_bytes(content[6..10].try_into().unwrap());
        let dict_helper = DictionaryHelper::new("dictionaries");
        let dict_data = dict_helper.load(dict_id).unwrap_or_else(|_| Vec::new());
        
        let mut cursor = 16;
        let mut count = 0;
        let mut decompressor = zstd::bulk::Decompressor::with_dictionary(&dict_data)?;
        
        while cursor + 16 <= content.len() {
             cursor += 8; // time
             let _count = u32::from_be_bytes(content[cursor..cursor+4].try_into().unwrap());
             cursor += 4;
             let len = u32::from_be_bytes(content[cursor..cursor+4].try_into().unwrap()) as usize;
             cursor += 4;
             
             if cursor + len > content.len() { break; }
             
             let compressed_blob = &content[cursor..cursor+len];
             cursor += len;
             
             if let Ok(decompressed) = decompressor.decompress(compressed_blob, 10 * 1024 * 1024) {
                 self.parse_blob(&decompressed);
                 count += 1;
             }
        }
        
        // Mark as indexed
        self.mark_indexed(&filename);
        
        Ok(count)
    }
    
    fn parse_blob(&mut self, data: &[u8]) {
        let mut reader = LbfReader::new(data);
        
        while reader.remaining() > 0 {
            // Try to parse a record; if we fail, abort this blob
            if self.parse_record(&mut reader).is_err() {
                break;
            }
        }
    }
    
    fn parse_record(&mut self, reader: &mut LbfReader) -> Result<(), ()> {
        let rec_type_byte = reader.read_u8().map_err(|_| ())?;
        let rec_type = RecordType::from(rec_type_byte);
        
        // Common Header: [Author(4)][Time(8)]
        let author_id = reader.read_u32().map_err(|_| ())?;
        let _time_us = reader.read_u64().map_err(|_| ())?;
        
        match rec_type {
            RecordType::Post => self.parse_post(reader, author_id),
            RecordType::Like | RecordType::Repost => {
                // [TargetID: 4][CID Len: 2][CID: N][Rkey Len: 2][Rkey: N]
                reader.skip(4).map_err(|_| ())?; // TargetID
                let cid_len = reader.read_u16().map_err(|_| ())? as usize;
                reader.skip(cid_len).map_err(|_| ())?;
                let rkey_len = reader.read_u16().map_err(|_| ())? as usize;
                reader.skip(rkey_len).map_err(|_| ())?;
                Ok(())
            }
            RecordType::Follow | RecordType::Block => {
                // [TargetID: 4]
                reader.skip(4).map_err(|_| ())?;
                Ok(())
            }
            RecordType::Delete => {
                // [ColID: 1][Rkey Len: 1][Rkey: N]
                reader.skip(1).map_err(|_| ())?; // ColID
                let rkey_len = reader.read_u8().map_err(|_| ())? as usize;
                reader.skip(rkey_len).map_err(|_| ())?;
                Ok(())
            }
            RecordType::ThreadGate => {
                // [Rkey Len: 1][Rkey: N]
                let rkey_len = reader.read_u8().map_err(|_| ())? as usize;
                reader.skip(rkey_len).map_err(|_| ())?;
                Ok(())
            }
            RecordType::Profile => {
                // [Flags: 1][DisplayName(2+N)][Desc(2+N)][Avatar(2+N)][Banner(2+N)]
                // + optional Labels, JoinedVia, CreatedAt based on flags
                let flags = reader.read_u8().map_err(|_| ())?;
                // DisplayName
                let dn_len = reader.read_u16().map_err(|_| ())? as usize;
                reader.skip(dn_len).map_err(|_| ())?;
                // Description
                let desc_len = reader.read_u16().map_err(|_| ())? as usize;
                reader.skip(desc_len).map_err(|_| ())?;
                // Avatar
                let av_len = reader.read_u16().map_err(|_| ())? as usize;
                reader.skip(av_len).map_err(|_| ())?;
                // Banner
                let bn_len = reader.read_u16().map_err(|_| ())? as usize;
                reader.skip(bn_len).map_err(|_| ())?;
                // Labels (0x01)
                if (flags & 0x01) != 0 {
                    reader.skip_string_list_u8().map_err(|_| ())?;
                }
                // JoinedVia (0x02)
                if (flags & 0x02) != 0 {
                    let jv_len = reader.read_u16().map_err(|_| ())? as usize;
                    reader.skip(jv_len).map_err(|_| ())?;
                }
                // CreatedAt (0x04)
                if (flags & 0x04) != 0 {
                    let ca_len = reader.read_u16().map_err(|_| ())? as usize;
                    reader.skip(ca_len).map_err(|_| ())?;
                }
                Ok(())
            }
            RecordType::PostGate => {
                // [PostURI(2+N)][DetachedCount: 1][DetachedURIs(2+N each)]
                let uri_len = reader.read_u16().map_err(|_| ())? as usize;
                reader.skip(uri_len).map_err(|_| ())?;
                let count = reader.read_u8().map_err(|_| ())? as usize;
                for _ in 0..count {
                    let d_len = reader.read_u16().map_err(|_| ())? as usize;
                    reader.skip(d_len).map_err(|_| ())?;
                }
                Ok(())
            }
            RecordType::ListItem => {
                // [ListURI(2+N)][SubjectID: 4][Rkey(1+N)]
                let uri_len = reader.read_u16().map_err(|_| ())? as usize;
                reader.skip(uri_len).map_err(|_| ())?;
                reader.skip(4).map_err(|_| ())?; // SubjectID
                let rkey_len = reader.read_u8().map_err(|_| ())? as usize;
                reader.skip(rkey_len).map_err(|_| ())?;
                Ok(())
            }
            RecordType::FeedGenerator => {
                // [Rkey(1+N)][DID(1+N)][DisplayName(1+N)][Desc(2+N)][HasAvatar: 1][Avatar?(1+N)][CreatedAt(1+N)]
                let rkey_len = reader.read_u8().map_err(|_| ())? as usize;
                reader.skip(rkey_len).map_err(|_| ())?;
                let did_len = reader.read_u8().map_err(|_| ())? as usize;
                reader.skip(did_len).map_err(|_| ())?;
                let dn_len = reader.read_u8().map_err(|_| ())? as usize;
                reader.skip(dn_len).map_err(|_| ())?;
                let desc_len = reader.read_u16().map_err(|_| ())? as usize;
                reader.skip(desc_len).map_err(|_| ())?;
                let has_avatar = reader.read_u8().map_err(|_| ())?;
                if has_avatar == 1 {
                    let av_len = reader.read_u8().map_err(|_| ())? as usize;
                    reader.skip(av_len).map_err(|_| ())?;
                }
                let ca_len = reader.read_u8().map_err(|_| ())? as usize;
                reader.skip(ca_len).map_err(|_| ())?;
                Ok(())
            }
            RecordType::GraphListBlock => {
                // [Rkey(1+N)][SubjectURI(2+N)]
                let rkey_len = reader.read_u8().map_err(|_| ())? as usize;
                reader.skip(rkey_len).map_err(|_| ())?;
                let uri_len = reader.read_u16().map_err(|_| ())? as usize;
                reader.skip(uri_len).map_err(|_| ())?;
                Ok(())
            }
            RecordType::ActorStatus => {
                // [Rkey(1+N)][Status(2+N)][Duration: i32][EmbedType + Embed?]
                let rkey_len = reader.read_u8().map_err(|_| ())? as usize;
                reader.skip(rkey_len).map_err(|_| ())?;
                let status_len = reader.read_u16().map_err(|_| ())? as usize;
                reader.skip(status_len).map_err(|_| ())?;
                reader.skip(4).map_err(|_| ())?; // duration i32
                reader.skip_embed().map_err(|_| ())?;
                Ok(())
            }
            RecordType::ChatDeclaration => {
                // [Rkey(1+N)][AllowIncoming: 1]
                let rkey_len = reader.read_u8().map_err(|_| ())? as usize;
                reader.skip(rkey_len).map_err(|_| ())?;
                reader.skip(1).map_err(|_| ())?; // AllowIncoming
                Ok(())
            }
            RecordType::Json => {
                // [Len: 4][JSON bytes]
                let json_len = reader.read_u32().map_err(|_| ())? as usize;
                reader.skip(json_len).map_err(|_| ())?;
                Ok(())
            }
        }
    }
    
    fn parse_post(&mut self, reader: &mut LbfReader, author_id: u32) -> Result<(), ()> {
        let flags = reader.read_u8().map_err(|_| ())?;
        
        // RKey
        let rkey_len = reader.read_u8().map_err(|_| ())? as usize;
        reader.skip(rkey_len).map_err(|_| ())?;
        
        // Text
        let text_len = reader.read_u16().map_err(|_| ())? as usize;
        reader.skip(text_len).map_err(|_| ())?;
        
        // Flag 0x01: Reply
        if (flags & 0x01) != 0 {
            let root_len = reader.read_u8().map_err(|_| ())? as usize;
            reader.skip(root_len).map_err(|_| ())?;
            let parent_len = reader.read_u8().map_err(|_| ())? as usize;
            reader.skip(parent_len).map_err(|_| ())?;
        }
        
        // Flag 0x02: Facets - extract tags!
        if (flags & 0x02) != 0 {
            let count = reader.read_u8().map_err(|_| ())? as usize;
            for _ in 0..count {
                reader.skip(4).map_err(|_| ())?; // start(2) + end(2)
                let ftype = reader.read_u8().map_err(|_| ())?;
                match ftype {
                    0 => reader.skip(4).map_err(|_| ())?, // Mention: DID u32
                    1 => {
                        // Link
                        let len = reader.read_u16().map_err(|_| ())? as usize;
                        reader.skip(len).map_err(|_| ())?;
                    }
                    2 => {
                        // Tag - INDEX THIS!
                        let tag = reader.read_string_u8("tag").map_err(|_| ())?;
                        self.add_term(&format!("tag:{}", tag), author_id);
                    }
                    _ => return Err(()),
                }
            }
        }
        
        // Flag 0x04: Embed - NOW WE CAN SKIP IT PROPERLY!
        if (flags & 0x04) != 0 {
            reader.skip_embed().map_err(|_| ())?;
        }
        
        // Flag 0x08: Langs - INDEX THIS!
        if (flags & 0x08) != 0 {
            let count = reader.read_u8().map_err(|_| ())? as usize;
            for _ in 0..count {
                let lang = reader.read_string_u8("lang").map_err(|_| ())?;
                self.add_term(&format!("lang:{}", lang), author_id);
            }
        }
        
        // Flag 0x10: Labels
        if (flags & 0x10) != 0 {
            reader.skip_string_list_u8().map_err(|_| ())?;
        }
        
        // Flag 0x20: Tags (post-level tags, different from facet hashtags)
        if (flags & 0x20) != 0 {
            reader.skip_string_list_u16().map_err(|_| ())?;
        }
        
        Ok(())
    }
}

