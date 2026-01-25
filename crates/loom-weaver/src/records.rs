use serde::{Deserialize, Serialize};

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BlobRef {
    #[serde(rename = "$link")]
    pub link: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Blob {
    #[serde(rename = "ref")]
    pub ref_link: BlobRef,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AspectRatio {
    pub width: u64,
    pub height: u64,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Subject {
    pub uri: String,
    pub cid: String,
}

// --- RECORDS ---

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Like {
    pub subject: Subject,
    pub created_at: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Repost {
    pub subject: Subject,
    pub created_at: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Follow {
    pub subject: String, // DID
    pub created_at: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    pub subject: String, // DID
    pub created_at: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SelfLabels {
    pub values: Vec<SelfLabel>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SelfLabel {
    pub val: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub avatar: Option<Blob>,
    pub banner: Option<Blob>,
    pub labels: Option<SelfLabels>,
    pub joined_via: Option<String>,
    pub created_at: Option<String>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Post {
    pub text: String,
    pub created_at: String,
    pub reply: Option<ReplyRef>,
    pub facets: Option<Vec<Facet>>,
    pub embed: Option<serde_json::Value>, // Complex embed parsing still needed, but less often recursive
    pub langs: Option<Vec<String>>,
    pub labels: Option<SelfLabels>,
    pub tags: Option<Vec<String>>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ReplyRef {
    pub root: Subject,
    pub parent: Subject,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Facet {
    pub index: ByteRange,
    pub features: Vec<serde_json::Value>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ByteRange {
    pub byte_start: i32,
    pub byte_end: i32,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGate {
    pub post: String, // URI
    pub created_at: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PostGate {
    pub post: String,
    pub detached_embedding_uris: Option<Vec<String>>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ListItem {
    pub subject: String, // DID being added to the list
    pub list: String, // URI of the List
    pub created_at: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FeedGenerator {
    pub did: String,
    pub display_name: String,
    pub description: Option<String>,
    pub avatar: Option<Blob>,
    pub created_at: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct GraphListBlock {
    pub subject: String, // URI of list
    pub created_at: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ActorStatus {
    pub status: String,
    pub duration_minutes: Option<u32>,
    pub embed: Option<serde_json::Value>,
    pub created_at: String,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ChatDeclaration {
    pub allow_incoming: String,
}

