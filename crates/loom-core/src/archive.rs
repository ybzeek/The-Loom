//! Loom Archive Format v5 - Self-Contained Archives
//!
//! File Layout:
//! ```text
//! [Header: 16 bytes]
//!   - Magic: "LOOM" (4 bytes)
//!   - Version: u16 (5 for this format)
//!   - Flags: u16 (bit 0 = has identity table)
//!   - DictID: u32 (compression dictionary ID)
//!   - Reserved: 4 bytes
//!
//! [Shuttles: variable]
//!   - [Time: u64][BatchID: u32][Len: u32][ZstdPayload: N]
//!   - ...repeated...
//!
//! [Identity Table: variable, Zstd compressed]
//!   - [Count: u32]
//!   - [Entry: [DID len: u16][DID: N bytes][ID: u32]]...
//!
//! [Footer: 16 bytes]
//!   - IdentityTableOffset: u64 (0 if no table)
//!   - IdentityTableCompressedLen: u32
//!   - Checksum: u32 (CRC32 of table)
//! ```

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write, Seek, SeekFrom, Cursor};
use byteorder::{BigEndian, ReadBytesExt, WriteBytesExt};
use anyhow::{Result, Context, bail};

pub const LOOM_MAGIC: &[u8; 4] = b"LOOM";
pub const LOOM_VERSION_V4: u16 = 2; // Legacy
pub const LOOM_VERSION_V5: u16 = 5; // Self-contained

/// Header Flags
pub const FLAG_HAS_IDENTITY_TABLE: u16 = 0x0001;

/// Parsed file header
#[derive(Debug, Clone)]
pub struct LoomHeader {
    pub version: u16,
    pub flags: u16,
    pub dict_id: u32,
}

impl LoomHeader {
    pub fn read<R: Read>(r: &mut R) -> Result<Self> {
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic)?;
        if &magic != LOOM_MAGIC {
            bail!("Invalid LOOM magic bytes");
        }
        
        let version = r.read_u16::<BigEndian>()?;
        let flags = r.read_u16::<BigEndian>()?;
        let dict_id = r.read_u32::<BigEndian>()?;
        let _reserved = r.read_u32::<BigEndian>()?;
        
        Ok(Self { version, flags, dict_id })
    }
    
    pub fn write<W: Write>(&self, w: &mut W) -> Result<()> {
        w.write_all(LOOM_MAGIC)?;
        w.write_u16::<BigEndian>(self.version)?;
        w.write_u16::<BigEndian>(self.flags)?;
        w.write_u32::<BigEndian>(self.dict_id)?;
        w.write_u32::<BigEndian>(0)?; // Reserved
        Ok(())
    }
    
    pub fn has_identity_table(&self) -> bool {
        self.flags & FLAG_HAS_IDENTITY_TABLE != 0
    }
}

/// Footer at the end of v5 files
#[derive(Debug, Clone)]
pub struct LoomFooter {
    pub identity_table_offset: u64,
    pub identity_table_len: u32,
    pub checksum: u32,
}

impl LoomFooter {
    pub const SIZE: usize = 16;
    
    pub fn read<R: Read>(r: &mut R) -> Result<Self> {
        Ok(Self {
            identity_table_offset: r.read_u64::<BigEndian>()?,
            identity_table_len: r.read_u32::<BigEndian>()?,
            checksum: r.read_u32::<BigEndian>()?,
        })
    }
    
    pub fn write<W: Write>(&self, w: &mut W) -> Result<()> {
        w.write_u64::<BigEndian>(self.identity_table_offset)?;
        w.write_u32::<BigEndian>(self.identity_table_len)?;
        w.write_u32::<BigEndian>(self.checksum)?;
        Ok(())
    }
}

/// The embedded identity table - maps u32 IDs to DID strings
#[derive(Debug, Clone, Default)]
pub struct IdentityTable {
    /// ID -> DID mapping (for rehydration)
    pub id_to_did: HashMap<u32, String>,
    /// DID -> ID mapping (for validation)
    pub did_to_id: HashMap<String, u32>,
}

impl IdentityTable {
    pub fn new() -> Self {
        Self::default()
    }
    
    /// Add a DID/ID pair
    pub fn insert(&mut self, id: u32, did: String) {
        self.id_to_did.insert(id, did.clone());
        self.did_to_id.insert(did, id);
    }
    
    /// Get DID by ID
    pub fn get_did(&self, id: u32) -> Option<&str> {
        self.id_to_did.get(&id).map(|s| s.as_str())
    }
    
    /// Get ID by DID
    pub fn get_id(&self, did: &str) -> Option<u32> {
        self.did_to_id.get(did).copied()
    }
    
    /// Number of entries
    pub fn len(&self) -> usize {
        self.id_to_did.len()
    }
    
    pub fn is_empty(&self) -> bool {
        self.id_to_did.is_empty()
    }
    
    /// Serialize to bytes (uncompressed)
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut buf = Vec::new();
        buf.write_u32::<BigEndian>(self.id_to_did.len() as u32)?;
        
        // Sort by ID for deterministic output
        let mut entries: Vec<_> = self.id_to_did.iter().collect();
        entries.sort_by_key(|(id, _)| *id);
        
        for (id, did) in entries {
            let did_bytes = did.as_bytes();
            if did_bytes.len() > u16::MAX as usize {
                bail!("DID too long: {}", did);
            }
            buf.write_u16::<BigEndian>(did_bytes.len() as u16)?;
            buf.write_all(did_bytes)?;
            buf.write_u32::<BigEndian>(*id)?;
        }
        
        Ok(buf)
    }
    
    /// Deserialize from bytes (uncompressed)
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        let mut cursor = Cursor::new(data);
        let count = cursor.read_u32::<BigEndian>()? as usize;
        
        let mut table = Self::new();
        for _ in 0..count {
            let did_len = cursor.read_u16::<BigEndian>()? as usize;
            let mut did_bytes = vec![0u8; did_len];
            cursor.read_exact(&mut did_bytes)?;
            let did = String::from_utf8(did_bytes)
                .context("Invalid UTF-8 in DID")?;
            let id = cursor.read_u32::<BigEndian>()?;
            table.insert(id, did);
        }
        
        Ok(table)
    }
    
    /// Compress the table with Zstd
    pub fn compress(&self) -> Result<Vec<u8>> {
        let raw = self.to_bytes()?;
        // Use level 19 for maximum compression on this small table
        let compressed = zstd::encode_all(Cursor::new(&raw), 19)?;
        Ok(compressed)
    }
    
    /// Decompress and parse
    pub fn decompress(data: &[u8]) -> Result<Self> {
        let raw = zstd::decode_all(Cursor::new(data))?;
        Self::from_bytes(&raw)
    }
}

/// Tracker for collecting DIDs used during archive writing
#[derive(Debug, Default)]
pub struct IdentityCollector {
    /// Set of (id, did) pairs seen
    seen_ids: HashSet<u32>,
    /// The actual mappings
    mappings: Vec<(u32, String)>,
}

impl IdentityCollector {
    pub fn new() -> Self {
        Self::default()
    }
    
    /// Record a DID/ID pair (deduplicates)
    pub fn record(&mut self, id: u32, did: &str) {
        if self.seen_ids.insert(id) {
            self.mappings.push((id, did.to_string()));
        }
    }
    
    /// Build the final table
    pub fn into_table(self) -> IdentityTable {
        let mut table = IdentityTable::new();
        for (id, did) in self.mappings {
            table.insert(id, did);
        }
        table
    }
    
    /// Number of unique IDs collected
    pub fn len(&self) -> usize {
        self.seen_ids.len()
    }
    
    pub fn is_empty(&self) -> bool {
        self.seen_ids.is_empty()
    }
}

/// Read the identity table from a v5 archive file
pub fn read_identity_table<R: Read + Seek>(reader: &mut R) -> Result<Option<IdentityTable>> {
    // Seek to end minus footer size
    reader.seek(SeekFrom::End(-(LoomFooter::SIZE as i64)))?;
    let footer = LoomFooter::read(reader)?;
    
    if footer.identity_table_offset == 0 {
        return Ok(None);
    }
    
    // Seek to table
    reader.seek(SeekFrom::Start(footer.identity_table_offset))?;
    let mut compressed = vec![0u8; footer.identity_table_len as usize];
    reader.read_exact(&mut compressed)?;
    
    // Verify checksum
    let actual_crc = crc32fast::hash(&compressed);
    if actual_crc != footer.checksum {
        bail!("Identity table checksum mismatch: expected {:08x}, got {:08x}", 
              footer.checksum, actual_crc);
    }
    
    let table = IdentityTable::decompress(&compressed)?;
    Ok(Some(table))
}

/// Calculate CRC32 for data
pub fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    
    #[test]
    fn test_identity_table_roundtrip() {
        let mut table = IdentityTable::new();
        table.insert(1, "did:plc:abc123".to_string());
        table.insert(2, "did:plc:def456".to_string());
        table.insert(1000, "did:plc:xyz789".to_string());
        
        // Serialize
        let bytes = table.to_bytes().unwrap();
        
        // Deserialize
        let recovered = IdentityTable::from_bytes(&bytes).unwrap();
        
        assert_eq!(recovered.len(), 3);
        assert_eq!(recovered.get_did(1), Some("did:plc:abc123"));
        assert_eq!(recovered.get_did(2), Some("did:plc:def456"));
        assert_eq!(recovered.get_did(1000), Some("did:plc:xyz789"));
    }
    
    #[test]
    fn test_identity_table_compression() {
        let mut table = IdentityTable::new();
        for i in 0..10000 {
            table.insert(i, format!("did:plc:user{:08}", i));
        }
        
        let raw = table.to_bytes().unwrap();
        let compressed = table.compress().unwrap();
        
        println!("Raw: {} bytes, Compressed: {} bytes, Ratio: {:.1}%", 
                 raw.len(), compressed.len(), 
                 (compressed.len() as f64 / raw.len() as f64) * 100.0);
        
        // Compression should be significant
        assert!(compressed.len() < raw.len() / 2);
        
        // Roundtrip
        let recovered = IdentityTable::decompress(&compressed).unwrap();
        assert_eq!(recovered.len(), 10000);
        assert_eq!(recovered.get_did(5000), Some("did:plc:user00005000"));
    }
    
    #[test]
    fn test_header_roundtrip() {
        let header = LoomHeader {
            version: LOOM_VERSION_V5,
            flags: FLAG_HAS_IDENTITY_TABLE,
            dict_id: 42,
        };
        
        let mut buf = Vec::new();
        header.write(&mut buf).unwrap();
        assert_eq!(buf.len(), 16);
        
        let mut cursor = Cursor::new(&buf);
        let recovered = LoomHeader::read(&mut cursor).unwrap();
        
        assert_eq!(recovered.version, LOOM_VERSION_V5);
        assert!(recovered.has_identity_table());
        assert_eq!(recovered.dict_id, 42);
    }
}
