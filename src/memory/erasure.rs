//! Backend contract for transactional, message-owned retention.

use std::sync::Arc;

/// Opaque, hashed identifiers. No message text belongs in this record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErasureOrigin {
    pub account: String,
    pub conversation: String,
    pub message: String,
}

impl ErasureOrigin {
    #[must_use]
    pub fn new(account: &str, conversation: &str, message: &str) -> Self {
        Self {
            account: crate::security::ramflux_aead::id_hash(account),
            conversation: crate::security::ramflux_aead::id_hash(conversation),
            message: crate::security::ramflux_aead::id_hash(message),
        }
    }

    /// The owner of this origin's conversation-level rows (the chat profile).
    /// Its message is [`CONVERSATION_OWNER`], which is never a message hash,
    /// so the erase of one message never matches it; a conversation or
    /// account erase lists it through [`ErasureStore::origins`].
    #[must_use]
    pub fn conversation_owner(&self) -> Self {
        Self {
            account: self.account.clone(),
            conversation: self.conversation.clone(),
            message: CONVERSATION_OWNER.to_owned(),
        }
    }

    #[must_use]
    pub fn is_conversation_owner(&self) -> bool {
        self.message == CONVERSATION_OWNER
    }
}

/// Message part of the conversation-level owner. Message parts are SHA-256
/// hex digests, so this value cannot collide with one.
pub const CONVERSATION_OWNER: &str = "conversation";

#[derive(Debug, thiserror::Error)]
#[error("memory capability unsupported: {0}")]
pub struct Unsupported(pub &'static str);

/// Synchronous object operations share the database writer and transaction
/// boundary with the erase index. Implementations must never publish an
/// unindexed object. Channel callers already perform synchronous local IO.
pub trait ErasureStore: Send + Sync {
    fn put_blob(&self, origin: &ErasureOrigin, kind: &str, key: &str, bytes: &[u8]) -> anyhow::Result<()>;
    /// Insert a blob only when no row exists for its key. The first writer
    /// stays the owner: a later origin never takes the erase index entry.
    /// Returns whether a row was inserted.
    fn put_blob_if_absent(&self, origin: &ErasureOrigin, kind: &str, key: &str, bytes: &[u8]) -> anyhow::Result<bool>;
    fn get_blob(&self, account: &str, conversation: &str, kind: &str, key: &str) -> anyhow::Result<Option<Vec<u8>>>;
    fn list_blobs(&self, account: &str, conversation: &str, kind: &str) -> anyhow::Result<Vec<(String, Vec<u8>)>>;
    /// Every blob of one kind in an account, oldest first, as
    /// `(conversation, key, bytes)` with the stored hashed identifiers.
    fn list_blobs_of_kind(&self, account: &str, kind: &str) -> anyhow::Result<Vec<(String, String, Vec<u8>)>>;
    fn remove_blob(&self, account: &str, conversation: &str, kind: &str, key: &str) -> anyhow::Result<()>;
    fn begin_delete(&self, origin: &ErasureOrigin) -> anyhow::Result<()>;
    fn is_deleted(&self, origin: &ErasureOrigin) -> anyhow::Result<bool>;
    fn origins(&self, account: &str, conversation: Option<&str>) -> anyhow::Result<Vec<ErasureOrigin>>;
    fn run_ids(&self, origin: &ErasureOrigin) -> anyhow::Result<Vec<String>>;
    /// Delete indexed data atomically. Keep the index until checkpoint succeeds.
    fn erase_rows(&self, origin: &ErasureOrigin) -> anyhow::Result<()>;
    /// Close the write fence and remove the index after the checkpoint.
    fn finish_delete(&self, origin: &ErasureOrigin) -> anyhow::Result<()>;
}

pub type SharedErasureStore = Arc<dyn ErasureStore>;
