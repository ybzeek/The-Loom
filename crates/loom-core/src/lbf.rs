use thiserror::Error;

/// Errors that can occur when parsing LBF binary data
#[derive(Error, Debug)]
pub enum LbfError {
    #[error("unexpected end of buffer: needed {needed} bytes, got {available}")]
    UnexpectedEof { needed: usize, available: usize },
    
    #[error("invalid record type: {0}")]
    InvalidRecordType(u8),
    
    #[error("invalid embed type: {0}")]
    InvalidEmbedType(u8),
    
    #[error("invalid facet type: {0}")]
    InvalidFacetType(u8),
    
    #[error("invalid UTF-8 in field '{field}': {source}")]
    InvalidUtf8 {
        field: &'static str,
        #[source]
        source: std::string::FromUtf8Error,
    },
    
    #[error("buffer overflow: {context}")]
    BufferOverflow { context: &'static str },
}

pub type LbfResult<T> = Result<T, LbfError>;

/// Safe buffer reader for parsing LBF records
pub struct LbfReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> LbfReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    
    #[inline]
    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }
    
    #[inline]
    pub fn position(&self) -> usize {
        self.pos
    }
    
    fn ensure(&self, n: usize) -> LbfResult<()> {
        if self.remaining() < n {
            Err(LbfError::UnexpectedEof {
                needed: n,
                available: self.remaining(),
            })
        } else {
            Ok(())
        }
    }
    
    pub fn read_u8(&mut self) -> LbfResult<u8> {
        self.ensure(1)?;
        let val = self.buf[self.pos];
        self.pos += 1;
        Ok(val)
    }
    
    pub fn read_u16(&mut self) -> LbfResult<u16> {
        self.ensure(2)?;
        let val = u16::from_be_bytes([self.buf[self.pos], self.buf[self.pos + 1]]);
        self.pos += 2;
        Ok(val)
    }
    
    pub fn read_u32(&mut self) -> LbfResult<u32> {
        self.ensure(4)?;
        let val = u32::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(val)
    }
    
    pub fn read_i32(&mut self) -> LbfResult<i32> {
        self.ensure(4)?;
        let val = i32::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(val)
    }
    
    pub fn read_u64(&mut self) -> LbfResult<u64> {
        self.ensure(8)?;
        let val = u64::from_be_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
            self.buf[self.pos + 4],
            self.buf[self.pos + 5],
            self.buf[self.pos + 6],
            self.buf[self.pos + 7],
        ]);
        self.pos += 8;
        Ok(val)
    }
    
    pub fn read_bytes(&mut self, len: usize) -> LbfResult<&'a [u8]> {
        self.ensure(len)?;
        let slice = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        Ok(slice)
    }
    
    pub fn read_string_u8(&mut self, field: &'static str) -> LbfResult<String> {
        let len = self.read_u8()? as usize;
        let bytes = self.read_bytes(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|e| LbfError::InvalidUtf8 { field, source: e })
    }
    
    pub fn read_string_u16(&mut self, field: &'static str) -> LbfResult<String> {
        let len = self.read_u16()? as usize;
        let bytes = self.read_bytes(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|e| LbfError::InvalidUtf8 { field, source: e })
    }
    
    pub fn read_string_u32(&mut self, field: &'static str) -> LbfResult<String> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_bytes(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|e| LbfError::InvalidUtf8 { field, source: e })
    }
    
    /// Skip n bytes
    pub fn skip(&mut self, n: usize) -> LbfResult<()> {
        self.ensure(n)?;
        self.pos += n;
        Ok(())
    }
    
    /// Skip an embed structure (recursive for RecordWithMedia)
    /// Embed types: 0=None, 1=Quote, 2=Images, 3=External, 4=RecordWithMedia, 5=Video
    pub fn skip_embed(&mut self) -> LbfResult<()> {
        let embed_type = self.read_u8()?;
        match embed_type {
            0 => Ok(()), // None - nothing to skip
            1 => {
                // Quote: [TargetAuthorID: 4][ColID: 1][CID Len: 2][CID][Rkey Len: 2][Rkey]
                self.skip(4)?; // TargetAuthorID
                self.skip(1)?; // ColID
                let cid_len = self.read_u16()? as usize;
                self.skip(cid_len)?;
                let rkey_len = self.read_u16()? as usize;
                self.skip(rkey_len)?;
                Ok(())
            }
            2 => {
                // Images: [Count: 1][For each: Alt(2+N), Link(2+N), Width(2), Height(2)]
                let count = self.read_u8()? as usize;
                for _ in 0..count {
                    let alt_len = self.read_u16()? as usize;
                    self.skip(alt_len)?;
                    let link_len = self.read_u16()? as usize;
                    self.skip(link_len)?;
                    self.skip(4)?; // width + height
                }
                Ok(())
            }
            3 => {
                // External: [URI(2+N)][Title(2+N)][Desc(2+N)][Thumb(2+N)]
                let uri_len = self.read_u16()? as usize;
                self.skip(uri_len)?;
                let title_len = self.read_u16()? as usize;
                self.skip(title_len)?;
                let desc_len = self.read_u16()? as usize;
                self.skip(desc_len)?;
                let thumb_len = self.read_u16()? as usize;
                self.skip(thumb_len)?;
                Ok(())
            }
            4 => {
                // RecordWithMedia: [Embed: Quote][Embed: Images or Video]
                // First is always Quote (type 1), second is Images (2) or Video (5)
                self.skip_embed()?; // Skip the quote
                self.skip_embed()?; // Skip the media
                Ok(())
            }
            5 => {
                // Video: [Link(2+N)][Width(2)][Height(2)][Alt(2+N)]
                let link_len = self.read_u16()? as usize;
                self.skip(link_len)?;
                self.skip(4)?; // width + height
                let alt_len = self.read_u16()? as usize;
                self.skip(alt_len)?;
                Ok(())
            }
            _ => Err(LbfError::InvalidEmbedType(embed_type)),
        }
    }
    
    /// Skip a facet list
    pub fn skip_facets(&mut self) -> LbfResult<()> {
        let count = self.read_u8()? as usize;
        for _ in 0..count {
            self.skip(4)?; // start(2) + end(2)
            let ftype = self.read_u8()?;
            match ftype {
                0 => self.skip(4)?, // Mention: DID u32
                1 => {
                    // Link: URI
                    let len = self.read_u16()? as usize;
                    self.skip(len)?;
                }
                2 => {
                    // Tag: String
                    let len = self.read_u8()? as usize;
                    self.skip(len)?;
                }
                _ => return Err(LbfError::InvalidFacetType(ftype)),
            }
        }
        Ok(())
    }
    
    /// Skip a string list (langs, labels)
    pub fn skip_string_list_u8(&mut self) -> LbfResult<()> {
        let count = self.read_u8()? as usize;
        for _ in 0..count {
            let len = self.read_u8()? as usize;
            self.skip(len)?;
        }
        Ok(())
    }
    
    /// Skip a string list with u16 lengths (tags)
    pub fn skip_string_list_u16(&mut self) -> LbfResult<()> {
        let count = self.read_u8()? as usize;
        for _ in 0..count {
            let len = self.read_u16()? as usize;
            self.skip(len)?;
        }
        Ok(())
    }
}

/// Loom Binary Format (LBF) Types
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RecordType {
    Json = 0,
    Like = 1,
    Post = 2,
    Follow = 3,
    Repost = 4,
    Block = 5,
    Delete = 6,
    ThreadGate = 7, 
    Profile = 8,
    PostGate = 9,
    ListItem = 10,
    FeedGenerator = 11,
    GraphListBlock = 12,
    ActorStatus = 13,
    ChatDeclaration = 14,
}

impl From<u8> for RecordType {
    fn from(v: u8) -> Self {
        match v {
            1 => Self::Like,
            2 => Self::Post,
            3 => Self::Follow,
            4 => Self::Repost,
            5 => Self::Block,
            6 => Self::Delete,
            7 => Self::ThreadGate,
            8 => Self::Profile,
            9 => Self::PostGate,
            10 => Self::ListItem,
            11 => Self::FeedGenerator,
            12 => Self::GraphListBlock,
            13 => Self::ActorStatus,
            14 => Self::ChatDeclaration,
            _ => Self::Json,
        }
    }
}

pub fn collection_to_u8(col: &str) -> u8 {
    match col {
        "app.bsky.feed.like" => 1,
        "app.bsky.feed.post" => 2,
        "app.bsky.graph.follow" => 3,
        "app.bsky.feed.repost" => 4,
        "app.bsky.graph.block" => 5,
        "app.bsky.graph.list" => 6,
        "app.bsky.graph.listitem" => 7,
        "app.bsky.actor.profile" => 8,
        "app.bsky.feed.threadgate" => 9,
        "app.bsky.graph.listblock" => 10,
        "app.bsky.feed.postgate" => 11,
        "app.bsky.feed.generator" => 12,
        "app.bsky.labeler.service" => 13,
        _ => 0
    }
}

/// Helper to pack a "Delete" operation
/// ... (existing pack_delete) ...
pub fn pack_delete(author_id: u32, time_us: u64, collection: &str, rkey: &str, buf: &mut Vec<u8>) {
    buf.reserve(32);
    buf.push(RecordType::Delete as u8);
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());
    
    let col_id = collection_to_u8(collection);
    buf.push(col_id);
    
    let rkey_bytes = rkey.as_bytes();
    buf.push(rkey_bytes.len() as u8);
    buf.extend_from_slice(rkey_bytes);
}

/// Helper to pack "ListItem" which links an actor to a list
/// Structure: [Type: 10][Author: 4][Time: 8][List URI: 2+N][Subject DID: 4][Rkey: 1+N]
pub fn pack_list_item(author_id: u32, time_us: u64, list_uri: &str, subject_id: u32, rkey: &str, buf: &mut Vec<u8>) {
    buf.reserve(64);
    buf.push(RecordType::ListItem as u8);
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());
    
    // List URI is usually at://did:plc.../app.bsky.graph.list/rkey
    // We can just store it as string for now, or decompose it.
    // Given it's a URI, let's store it fully to be safe.
    let l_b = list_uri.as_bytes();
    buf.extend_from_slice(&(l_b.len() as u16).to_be_bytes());
    buf.extend_from_slice(l_b);

    // Subject (Person being added)
    buf.extend_from_slice(&subject_id.to_be_bytes());

    // RKey of the item
    let r_b = rkey.as_bytes();
    buf.push(r_b.len() as u8);
    buf.extend_from_slice(r_b);
}

/// Helper to pack "FeedGenerator" (Type 11)
pub fn pack_feed_generator(
    author_id: u32,
    time_us: u64,
    rkey: &str,
    did: &str,
    display_name: &str,
    description: Option<&str>,
    avatar_link: Option<&str>,
    created_at: &str,
    buf: &mut Vec<u8>
) {
    buf.reserve(128);
    buf.push(RecordType::FeedGenerator as u8);
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());

    let r_b = rkey.as_bytes();
    buf.push(r_b.len() as u8); 
    buf.extend_from_slice(r_b);

    let d_b = did.as_bytes();
    buf.push(d_b.len() as u8);
    buf.extend_from_slice(d_b);

    let dn_b = display_name.as_bytes();
    buf.push(dn_b.len() as u8);
    buf.extend_from_slice(dn_b);

    if let Some(desc) = description {
        let dc_b = desc.as_bytes();
        buf.extend_from_slice(&(dc_b.len() as u16).to_be_bytes());
        buf.extend_from_slice(dc_b);
    } else {
        buf.extend_from_slice(&0u16.to_be_bytes());
    }

    if let Some(link) = avatar_link {
         buf.push(1);
         let l_b = link.as_bytes();
         buf.push(l_b.len() as u8);
         buf.extend_from_slice(l_b);
    } else {
         buf.push(0);
    }
    
    let c_b = created_at.as_bytes();
    buf.push(c_b.len() as u8);
    buf.extend_from_slice(c_b);
}

/// Helper to pack "GraphListBlock" (Type 12)
pub fn pack_graph_list_block(
    author_id: u32,
    time_us: u64,
    rkey: &str,
    subject_uri: &str,
    buf: &mut Vec<u8>
) {
    buf.reserve(64);
    buf.push(RecordType::GraphListBlock as u8);
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());

    let r_b = rkey.as_bytes();
    buf.push(r_b.len() as u8);
    buf.extend_from_slice(r_b);

    let s_b = subject_uri.as_bytes();
    buf.extend_from_slice(&(s_b.len() as u16).to_be_bytes());
    buf.extend_from_slice(s_b);
}

/// Helper to pack "ActorStatus" (Type 13)
pub fn pack_actor_status(
    author_id: u32,
    time_us: u64,
    rkey: &str,
    status: &str,
    duration_minutes: Option<u32>,
    embed: Option<&Embed>,
    buf: &mut Vec<u8>
) {
     buf.reserve(64);
     buf.push(RecordType::ActorStatus as u8);
     buf.extend_from_slice(&author_id.to_be_bytes());
     buf.extend_from_slice(&time_us.to_be_bytes());

     let r_b = rkey.as_bytes();
     buf.push(r_b.len() as u8);
     buf.extend_from_slice(r_b);

     let s_b = status.as_bytes();
     // Status can be up to 128 graphemes, which can exceed 255 bytes in UTF-8
     buf.extend_from_slice(&(s_b.len() as u16).to_be_bytes());
     buf.extend_from_slice(s_b);
     
     if let Some(d) = duration_minutes {
        buf.extend_from_slice(&(d as i32).to_be_bytes());
     } else {
        buf.extend_from_slice(&(-1i32).to_be_bytes());
     }
     
     if let Some(e) = embed {
         encode_embed(buf, e);
     } else {
         buf.push(0);
     }
}

/// Helper to pack "ChatDeclaration" (Type 14)
pub fn pack_chat_declaration(
    author_id: u32,
    time_us: u64,
    rkey: &str,
    allow_incoming: &str,
    buf: &mut Vec<u8>
) {
    buf.reserve(32);
    buf.push(RecordType::ChatDeclaration as u8);
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());

    let r_b = rkey.as_bytes();
    buf.push(r_b.len() as u8);
    buf.extend_from_slice(r_b);
    
    let mode = match allow_incoming {
        "all" => 1,
        "following" => 2,
        "none" => 3,
        _ => 0,
    };
    buf.push(mode);
}

#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub alt: String,
    pub link: String, // The blob Ref link (CID)
    pub aspect: Option<(u16, u16)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Video {
    pub link: String, // Blob Ref
    pub aspect: Option<(u16, u16)>,
    pub alt: Option<String>, // Captions/Alt sometimes present
}

#[derive(Debug, Clone, PartialEq)]
pub struct External {
    pub uri: String,
    pub title: String,
    pub description: String,
    pub thumb: Option<String>, // Blob Ref
}

#[derive(Debug, Clone, PartialEq)]
pub enum Embed {
    Quote(u32, u8, String, String), // target_id, col_id, cid, rkey
    Images(Vec<Image>),
    External(External),
    RecordWithMedia(Box<Embed>, Box<Embed>), // Media, Quote
    Video(Video),
}

/// Helper to pack a "Like" or "Repost" into bytes
/// Structure: [Type: 1/4][Author: 4][Time: 8][TargetID: 4][CID Len: 2][CID: N][Rkey Len: 2][Rkey: N]
pub fn pack_pointer(record_type: RecordType, author_id: u32, time_us: u64, target_author_id: u32, subject_cid: &str, rkey: &str, buf: &mut Vec<u8>) {
    buf.reserve(64);
    buf.push(record_type as u8);
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());
    // NEW: Target Author ID (Who are we liking?)
    buf.extend_from_slice(&target_author_id.to_be_bytes());
    
    let cid_bytes = subject_cid.as_bytes();
    buf.extend_from_slice(&(cid_bytes.len() as u16).to_be_bytes());
    buf.extend_from_slice(cid_bytes);

    let rkey_bytes = rkey.as_bytes();
    buf.extend_from_slice(&(rkey_bytes.len() as u16).to_be_bytes());
    buf.extend_from_slice(rkey_bytes);
}

/// Helper to pack "Follow" or "Block" into bytes (Social Graph)
/// Structure: [Type: 3/5][Author: 4][Time: 8][TargetID: 4]
pub fn pack_graph(record_type: RecordType, author_id: u32, time_us: u64, target_id: u32, buf: &mut Vec<u8>) {
    buf.reserve(17);
    buf.push(record_type as u8);
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());
    buf.extend_from_slice(&target_id.to_be_bytes());
}

#[derive(Debug, Clone, PartialEq)]
pub enum FacetType {
    Mention(u32), // Resolved Target ID
    Link(String),
    Tag(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Facet {
    pub start: i32,
    pub end: i32,
    pub content: FacetType,
}

/// Helper to pack a "Like" into bytes
/// Structure: [Type: 1][Author: 4][Time: 8][TargetID: 4][CID: 36][Rkey Len: 2][Rkey: N]
pub fn pack_like(author_id: u32, time_us: u64, target_author_id: u32, subject_cid: &str, rkey: &str, buf: &mut Vec<u8>) {
    pack_pointer(RecordType::Like, author_id, time_us, target_author_id, subject_cid, rkey, buf)
}

/// Helper to pack a "Post" into bytes
/// Structure: [Type: 2][Author: 4][Time: 8][Flags: 1][RkeyLen: 1][Rkey...][TextLen: 2][Text...][(If Reply) RootCIDLen: 1][RootCID...][ParentCIDLen: 1][ParentCID...]
/// Flags:
/// 0x01 = Has Reply
/// 0x02 = Has Facets
/// 0x04 = Has Embed
pub fn pack_post(
    author_id: u32, 
    time_us: u64, 
    post_rkey: &str, 
    text: &str, 
    reply: Option<(&str, &str)>, 
    facets: Option<&[Facet]>, 
    embed: Option<&Embed>,
    langs: Option<&[String]>,
    labels: Option<&[String]>,
    tags: Option<&[String]>, 
    buf: &mut Vec<u8>
) {
    // Estimate size
    buf.reserve(128);
    buf.push(RecordType::Post as u8);
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());
    
    // Flags: 0x01 = Reply, 0x02 = Facets, 0x04 = Embed, 0x08 = Langs, 0x10 = Labels, 0x20 = Tags
    let mut flags: u8 = 0;
    if reply.is_some() { flags |= 0x01; }
    if facets.is_some() && !facets.unwrap().is_empty() { flags |= 0x02; }
    if embed.is_some() { flags |= 0x04; }
    if langs.is_some() && !langs.unwrap().is_empty() { flags |= 0x08; }
    if labels.is_some() && !labels.unwrap().is_empty() { flags |= 0x10; }
    if tags.is_some() && !tags.unwrap().is_empty() { flags |= 0x20; }

    buf.push(flags);
    
    // NEW: Post Rkey (Needed for replay)
    let rkey_bytes = post_rkey.as_bytes();
    buf.push(rkey_bytes.len() as u8);
    buf.extend_from_slice(rkey_bytes);
    
    let text_bytes = text.as_bytes();
    buf.extend_from_slice(&(text_bytes.len() as u16).to_be_bytes());
    buf.extend_from_slice(text_bytes);
    
    if let Some((root, parent)) = reply {
         let r_b = root.as_bytes();
         buf.extend_from_slice(&(r_b.len() as u8).to_be_bytes());
         buf.extend_from_slice(r_b);
         
         let p_b = parent.as_bytes();
         buf.extend_from_slice(&(p_b.len() as u8).to_be_bytes());
         buf.extend_from_slice(p_b);
    }
    
    if let Some(f_list) = facets {
        if !f_list.is_empty() {
             let count = f_list.len();
             buf.push(count as u8);
             for f in f_list {
                buf.extend_from_slice(&(f.start as u16).to_be_bytes());
                buf.extend_from_slice(&(f.end as u16).to_be_bytes());
                match &f.content {
                    FacetType::Mention(did_id) => {
                        buf.push(0); // Type 0: Mention
                        buf.extend_from_slice(&did_id.to_be_bytes());
                    },
                    FacetType::Link(uri) => {
                        buf.push(1); // Type 1: Link
                        let u_b = uri.as_bytes();
                        buf.extend_from_slice(&(u_b.len() as u16).to_be_bytes());
                        buf.extend_from_slice(u_b);
                    },
                    FacetType::Tag(tag) => {
                        buf.push(2); // Type 2: Tag
                        let t_b = tag.as_bytes();
                        buf.push(t_b.len() as u8);
                        buf.extend_from_slice(t_b);
                    }
                }
             }
        }
    }
    
    if let Some(e) = embed {
        encode_embed(buf, e);
    }
    
    if let Some(list) = langs {
        if !list.is_empty() {
             buf.push(list.len() as u8);
             for l in list {
                let l_b = l.as_bytes();
                buf.push(l_b.len() as u8);
                buf.extend_from_slice(l_b);
             }
        }
    }

    if let Some(list) = labels {
        if !list.is_empty() {
             buf.push(list.len() as u8);
             for l in list {
                let l_b = l.as_bytes();
                buf.push(l_b.len() as u8);
                buf.extend_from_slice(l_b);
             }
        }
    }

    if let Some(list) = tags {
        if !list.is_empty() {
             buf.push(list.len() as u8);
             for t in list {
                let t_b = t.as_bytes();
                // Tags can be longer than 255 bytes? Usually not, but allow u16 just in case
                buf.extend_from_slice(&(t_b.len() as u16).to_be_bytes());
                buf.extend_from_slice(t_b);
             }
        }
    }
}

fn encode_embed(buf: &mut Vec<u8>, embed: &Embed) {
    match embed {
        Embed::Quote(target_did, col_id, cid, rkey) => {
            buf.push(1); // Type 1: Quote
            buf.extend_from_slice(&target_did.to_be_bytes());
            buf.push(*col_id); // Collection ID
            
            let c_b = cid.as_bytes();
            buf.extend_from_slice(&(c_b.len() as u16).to_be_bytes());
            buf.extend_from_slice(c_b);
            
            let r_b = rkey.as_bytes();
            buf.extend_from_slice(&(r_b.len() as u16).to_be_bytes());
            buf.extend_from_slice(r_b);
        },
        Embed::Images(images) => {
            buf.push(2); // Type 2: Images
            buf.push(images.len() as u8);
            for img in images {
                let a_b = img.alt.as_bytes();
                buf.extend_from_slice(&(a_b.len() as u16).to_be_bytes());
                buf.extend_from_slice(a_b);
                
                let l_b = img.link.as_bytes();
                buf.extend_from_slice(&(l_b.len() as u16).to_be_bytes());
                buf.extend_from_slice(l_b);
                
                if let Some((w, h)) = img.aspect {
                    buf.extend_from_slice(&w.to_be_bytes());
                    buf.extend_from_slice(&h.to_be_bytes());
                } else {
                    buf.extend_from_slice(&0u16.to_be_bytes());
                    buf.extend_from_slice(&0u16.to_be_bytes());
                }
            }
        },
        Embed::External(ext) => {
            buf.push(3); // Type 3: External
            
            let u_b = ext.uri.as_bytes();
            buf.extend_from_slice(&(u_b.len() as u16).to_be_bytes());
            buf.extend_from_slice(u_b);
            
            let t_b = ext.title.as_bytes();
            buf.extend_from_slice(&(t_b.len() as u16).to_be_bytes());
            buf.extend_from_slice(t_b);
            
            let d_b = ext.description.as_bytes();
            buf.extend_from_slice(&(d_b.len() as u16).to_be_bytes());
            buf.extend_from_slice(d_b);
            
            if let Some(th) = &ext.thumb {
                let th_b = th.as_bytes();
                buf.extend_from_slice(&(th_b.len() as u16).to_be_bytes());
                buf.extend_from_slice(th_b);
            } else {
                buf.extend_from_slice(&0u16.to_be_bytes());
            }
        },
        Embed::RecordWithMedia(media, record) => {
             buf.push(4); // Type 4: Media + Quote
             encode_embed(buf, media);
             encode_embed(buf, record);
        },
        Embed::Video(vid) => {
             buf.push(5); // Type 5: Video
             
             let l_b = vid.link.as_bytes();
             buf.extend_from_slice(&(l_b.len() as u16).to_be_bytes());
             buf.extend_from_slice(l_b);
             
             if let Some((w, h)) = vid.aspect {
                 buf.extend_from_slice(&w.to_be_bytes());
                 buf.extend_from_slice(&h.to_be_bytes());
             } else {
                 buf.extend_from_slice(&0u16.to_be_bytes());
                 buf.extend_from_slice(&0u16.to_be_bytes());
             }
             
             if let Some(alt) = &vid.alt {
                 let a_b = alt.as_bytes();
                 buf.extend_from_slice(&(a_b.len() as u16).to_be_bytes());
                 buf.extend_from_slice(a_b);
             } else {
                 buf.extend_from_slice(&0u16.to_be_bytes());
             }
        }
    }
}

pub fn pack_thread_gate(author_id: u32, time_us: u64, post_rkey: &str, buf: &mut Vec<u8>) {
    buf.reserve(32);
    buf.push(RecordType::ThreadGate as u8);
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());
    
    let rkey_bytes = post_rkey.as_bytes();
    buf.push(rkey_bytes.len() as u8);
    buf.extend_from_slice(rkey_bytes);
    
    // We ignore rules for now in v5, just capturing the event existence and link to post.
    // If strict replay is needed for thread gates, we can add rules later.
    // Given the low volume, this is enough to establish "Graph Validity" (that a gate exists).
}

pub fn pack_profile(
    author_id: u32,
    time_us: u64,
    display_name: Option<&str>,
    description: Option<&str>,
    avatar_cid: Option<&str>,
    banner_cid: Option<&str>,
    labels: Option<&[String]>,
    joined_via: Option<&str>,
    created_at: Option<&str>,
    buf: &mut Vec<u8>
) {
    buf.reserve(128);
    buf.push(RecordType::Profile as u8);
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());
    
    // FLAGS: 0x01 = Labels, 0x02 = JoinedVia, 0x04 = CreatedAt
    let mut flags: u8 = 0;
    if labels.is_some() && !labels.unwrap().is_empty() { flags |= 0x01; }
    if joined_via.is_some() { flags |= 0x02; }
    if created_at.is_some() { flags |= 0x04; }
    buf.push(flags);

    // Display Name
    if let Some(dn) = display_name {
        let b = dn.as_bytes();
        buf.extend_from_slice(&(b.len() as u16).to_be_bytes());
        buf.extend_from_slice(b);
    } else {
        buf.extend_from_slice(&0u16.to_be_bytes());
    }

    // Description
    if let Some(desc) = description {
        let b = desc.as_bytes();
        buf.extend_from_slice(&(b.len() as u16).to_be_bytes());
        buf.extend_from_slice(b);
    } else {
        buf.extend_from_slice(&0u16.to_be_bytes());
    }

    // Avatar CID
    if let Some(cid) = avatar_cid {
        let b = cid.as_bytes();
        buf.extend_from_slice(&(b.len() as u16).to_be_bytes());
        buf.extend_from_slice(b);
    } else {
        buf.extend_from_slice(&0u16.to_be_bytes());
    }

    // Banner CID
    if let Some(cid) = banner_cid {
        let b = cid.as_bytes();
        buf.extend_from_slice(&(b.len() as u16).to_be_bytes());
        buf.extend_from_slice(b);
    } else {
        buf.extend_from_slice(&0u16.to_be_bytes());
    }

    if let Some(list) = labels {
        if !list.is_empty() {
             buf.push(list.len() as u8);
             for l in list {
                let l_b = l.as_bytes();
                buf.push(l_b.len() as u8);
                buf.extend_from_slice(l_b);
             }
        }
    }

    if let Some(jv) = joined_via {
        let b = jv.as_bytes();
        buf.extend_from_slice(&(b.len() as u16).to_be_bytes());
        buf.extend_from_slice(b);
    }

    if let Some(ca) = created_at {
        let b = ca.as_bytes();
        buf.extend_from_slice(&(b.len() as u16).to_be_bytes());
        buf.extend_from_slice(b);
    }
}

pub fn pack_post_gate(author_id: u32, time_us: u64, post_uri: &str, detached_uris: &[String], buf: &mut Vec<u8>) {
    buf.reserve(64);
    buf.push(RecordType::PostGate as u8);
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());

    let p_b = post_uri.as_bytes();
    buf.extend_from_slice(&(p_b.len() as u16).to_be_bytes());
    buf.extend_from_slice(p_b);

    // Detached URIs count
    buf.push(detached_uris.len() as u8);
    for uri in detached_uris {
        let u_b = uri.as_bytes();
        buf.extend_from_slice(&(u_b.len() as u16).to_be_bytes());
        buf.extend_from_slice(u_b);
    }
}

/// Helper to pack generic JSON
pub fn pack_json(author_id: u32, time_us: u64, json_data: &[u8], buf: &mut Vec<u8>) {
    buf.reserve(1 + 4 + 8 + 4 + json_data.len());
    buf.push(RecordType::Json as u8);
    // We store Author/Time in LBF header even for JSON to normalize parsing
    buf.extend_from_slice(&author_id.to_be_bytes());
    buf.extend_from_slice(&time_us.to_be_bytes());
    
    buf.extend_from_slice(&(json_data.len() as u32).to_be_bytes());
    buf.extend_from_slice(json_data);
}

#[cfg(test)]
mod tests {
    use super::*;
    
    #[test]
    fn test_lbf_reader_basic() {
        let data = vec![0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
        let mut reader = LbfReader::new(&data);
        
        assert_eq!(reader.remaining(), 8);
        assert_eq!(reader.read_u8().unwrap(), 0x01);
        assert_eq!(reader.read_u16().unwrap(), 0x0203);
        assert_eq!(reader.remaining(), 5);
    }
    
    #[test]
    fn test_lbf_reader_eof() {
        let data = vec![0x01];
        let mut reader = LbfReader::new(&data);
        
        assert!(reader.read_u16().is_err());
    }
    
    #[test]
    fn test_lbf_reader_string() {
        let data = vec![0x05, b'h', b'e', b'l', b'l', b'o'];
        let mut reader = LbfReader::new(&data);
        
        assert_eq!(reader.read_string_u8("test").unwrap(), "hello");
    }
    
    #[test]
    fn test_pack_like_roundtrip() {
        let mut buf = Vec::new();
        pack_like(42, 1234567890, 123, "bafycid123", "abc123", &mut buf);
        
        let mut reader = LbfReader::new(&buf);
        assert_eq!(reader.read_u8().unwrap(), RecordType::Like as u8);
        assert_eq!(reader.read_u32().unwrap(), 42); // author_id
        assert_eq!(reader.read_u64().unwrap(), 1234567890); // time_us
        assert_eq!(reader.read_u32().unwrap(), 123); // target_author_id
        assert_eq!(reader.read_string_u16("cid").unwrap(), "bafycid123");
        assert_eq!(reader.read_string_u16("rkey").unwrap(), "abc123");
        assert_eq!(reader.remaining(), 0);
    }
    
    #[test]
    fn test_pack_follow_roundtrip() {
        let mut buf = Vec::new();
        pack_graph(RecordType::Follow, 42, 9999999, 123, &mut buf);
        
        let mut reader = LbfReader::new(&buf);
        assert_eq!(reader.read_u8().unwrap(), RecordType::Follow as u8);
        assert_eq!(reader.read_u32().unwrap(), 42);
        assert_eq!(reader.read_u64().unwrap(), 9999999);
        assert_eq!(reader.read_u32().unwrap(), 123);
        assert_eq!(reader.remaining(), 0);
    }
    
    #[test]
    fn test_pack_delete_roundtrip() {
        let mut buf = Vec::new();
        pack_delete(42, 1234567890, "app.bsky.feed.like", "abc123", &mut buf);
        
        let mut reader = LbfReader::new(&buf);
        assert_eq!(reader.read_u8().unwrap(), RecordType::Delete as u8);
        assert_eq!(reader.read_u32().unwrap(), 42);
        assert_eq!(reader.read_u64().unwrap(), 1234567890);
        assert_eq!(reader.read_u8().unwrap(), 1); // collection_to_u8("app.bsky.feed.like") = 1
        assert_eq!(reader.read_string_u8("rkey").unwrap(), "abc123");
        assert_eq!(reader.remaining(), 0);
    }
    
    #[test]
    fn test_pack_post_minimal() {
        let mut buf = Vec::new();
        pack_post(42, 1234567890, "rkey123", "Hello world!", None, None, None, None, None, None, &mut buf);
        
        let mut reader = LbfReader::new(&buf);
        assert_eq!(reader.read_u8().unwrap(), RecordType::Post as u8);
        assert_eq!(reader.read_u32().unwrap(), 42);
        assert_eq!(reader.read_u64().unwrap(), 1234567890);
        assert_eq!(reader.read_u8().unwrap(), 0); // flags = 0 (no optional fields)
        assert_eq!(reader.read_string_u8("rkey").unwrap(), "rkey123");
        assert_eq!(reader.read_string_u16("text").unwrap(), "Hello world!");
        assert_eq!(reader.remaining(), 0);
    }
    
    #[test]
    fn test_pack_post_with_reply() {
        let mut buf = Vec::new();
        pack_post(42, 1234567890, "rkey123", "Reply!", Some(("root_uri", "parent_uri")), None, None, None, None, None, &mut buf);
        
        let mut reader = LbfReader::new(&buf);
        assert_eq!(reader.read_u8().unwrap(), RecordType::Post as u8);
        reader.skip(4 + 8).unwrap(); // author + time
        let flags = reader.read_u8().unwrap();
        assert!(flags & 0x01 != 0); // has reply flag
        reader.read_string_u8("rkey").unwrap();
        reader.read_string_u16("text").unwrap();
        assert_eq!(reader.read_string_u8("root").unwrap(), "root_uri");
        assert_eq!(reader.read_string_u8("parent").unwrap(), "parent_uri");
    }
    
    #[test]
    fn test_pack_chat_declaration_roundtrip() {
        let mut buf = Vec::new();
        pack_chat_declaration(42, 1234567890, "self", "following", &mut buf);
        
        let mut reader = LbfReader::new(&buf);
        assert_eq!(reader.read_u8().unwrap(), RecordType::ChatDeclaration as u8);
        assert_eq!(reader.read_u32().unwrap(), 42);
        assert_eq!(reader.read_u64().unwrap(), 1234567890);
        assert_eq!(reader.read_string_u8("rkey").unwrap(), "self");
        assert_eq!(reader.read_u8().unwrap(), 2); // "following" = 2
    }
    
    #[test]
    fn test_collection_mapping() {
        assert_eq!(collection_to_u8("app.bsky.feed.like"), 1);
        assert_eq!(collection_to_u8("app.bsky.feed.post"), 2);
        assert_eq!(collection_to_u8("app.bsky.graph.follow"), 3);
        assert_eq!(collection_to_u8("app.bsky.feed.repost"), 4);
        assert_eq!(collection_to_u8("app.bsky.graph.block"), 5);
        assert_eq!(collection_to_u8("unknown.collection"), 0);
    }
    
    #[test]
    fn test_record_type_roundtrip() {
        for i in 0u8..=14 {
            let rt: RecordType = i.into();
            assert_eq!(rt as u8, i);
        }
        // Unknown maps to Json
        let rt: RecordType = 255u8.into();
        assert_eq!(rt, RecordType::Json);
    }
}