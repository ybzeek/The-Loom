use std::io::Write;
use byteorder::{BigEndian, WriteBytesExt};

/// 1 byte enum for high-level event type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LoomEventKind {
    Commit = 1,
    Identity = 2,
    Account = 3,
    Unknown = 255,
}

impl From<&str> for LoomEventKind {
    fn from(s: &str) -> Self {
        match s {
            "commit" => LoomEventKind::Commit,
            "identity" => LoomEventKind::Identity,
            "account" => LoomEventKind::Account,
            _ => LoomEventKind::Unknown,
        }
    }
}

/// 1 byte enum for the collection (The 99% case)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LoomCollection {
    Post = 1,     // app.bsky.feed.post
    Like = 2,     // app.bsky.feed.like
    Follow = 3,   // app.bsky.graph.follow
    Repost = 4,   // app.bsky.feed.repost
    Profile = 5,  // app.bsky.actor.profile
    Block = 6,    // app.bsky.graph.block
    Unknown = 0,
}

impl From<&str> for LoomCollection {
    fn from(s: &str) -> Self {
        match s {
            "app.bsky.feed.post" => LoomCollection::Post,
            "app.bsky.feed.like" => LoomCollection::Like,
            "app.bsky.graph.follow" => LoomCollection::Follow,
            "app.bsky.feed.repost" => LoomCollection::Repost,
            "app.bsky.actor.profile" => LoomCollection::Profile,
            "app.bsky.graph.block" => LoomCollection::Block,
            _ => LoomCollection::Unknown,
        }
    }
}

/// The Binary Packed Header (Zero-Copy friendly)
/// 
/// [Timestamp: 8] [LoomID: 4] [Kind: 1] [Coll: 1] [PayloadLen: 4]
/// Total: 18 Bytes
pub struct LoomBinaryHeader {
    pub time_us: u64,
    pub loom_id: u32,
    pub kind: LoomEventKind,
    pub collection: LoomCollection,
    pub payload_len: u32,
}

impl LoomBinaryHeader {
    pub fn write<W: Write>(&self, mut w: W) -> std::io::Result<()> {
        w.write_u64::<BigEndian>(self.time_us)?;
        w.write_u32::<BigEndian>(self.loom_id)?;
        w.write_u8(self.kind as u8)?;
        w.write_u8(self.collection as u8)?;
        w.write_u32::<BigEndian>(self.payload_len)?;
        Ok(())
    }
}
