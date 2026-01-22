use serde::{Deserialize, Serialize};

/// The internal Integer ID used for everything in The Loom.
/// 4 bytes = max 4 billion identities. Plenty for now.
pub type LoomID = u32;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityEntry {
    pub did: String,
    // later we add handle, keys, etc.
}
