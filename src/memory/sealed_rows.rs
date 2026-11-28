//! The store contract of the one-time reseal of sealed message rows.
//!
//! The encrypted scope owns the pass (which rows are its own, how a part is
//! opened and sealed again); a backend that can run it exposes a
//! [`SealedRowStore`] through `Memory::sealed_row_store`. The store owns the
//! write transaction of each chunk: it re-reads the rows, sets aside rows with
//! unsettled recovery work, calls the scope's transform, keeps recovery
//! receipts verifiable, and moves the persisted cursor, all in one transaction.
//! Every store write runs with no erasure origin, so a reseal never changes
//! which message owns a row.

/// One message row as the reseal pass reads it.
pub struct SealedRow {
    pub id: i64,
    pub event_id: String,
    pub idempotency_key: Option<String>,
    pub content: String,
    pub raw_payload_json: Option<String>,
}

/// The rewritten parts of one row.
pub struct ResealedParts {
    pub content: String,
    pub raw_payload_json: Option<String>,
}

/// Why a chunk was abandoned; the transaction is rolled back.
#[derive(Debug, thiserror::Error)]
pub enum ResealStop {
    #[error("account key unavailable")]
    KeyUnavailable,
    #[error("recovery key unavailable")]
    RecoveryKeyUnavailable,
    #[error("reseal transform failed")]
    Transform,
}

/// What one chunk did.
pub struct ChunkOutcome {
    pub changed: usize,
    pub receipts_rebound: usize,
    /// Smallest id in the chunk left alone because recovery work is unsettled.
    pub first_blocked: Option<i64>,
}

pub type ResealTransform<'a> = dyn Fn(&SealedRow) -> Result<Option<ResealedParts>, ResealStop> + Send + Sync + 'a;

/// Process-wide state of one scope's pass on one database.
#[derive(Default)]
pub struct ResealState {
    pub done: std::sync::atomic::AtomicBool,
    pub running: std::sync::atomic::AtomicBool,
    pub started_once: std::sync::atomic::AtomicBool,
    pub last_failure: parking_lot::Mutex<Option<std::time::Instant>>,
}

/// Blocking store operations of the pass; called from `spawn_blocking`. Every write runs with no erasure origin.
pub trait SealedRowStore: Send + Sync {
    /// Shared state for `scope_tag` on this database (same `Arc` for every handle on the same file).
    fn reseal_state(&self, scope_tag: &str) -> std::sync::Arc<ResealState>;
    /// Whether the transcript index triggers are in this build's form (or absent).
    fn index_ready(&self) -> anyhow::Result<bool>;
    /// The stored cursor of `scope_tag`; 0 when absent or written by an older format.
    fn reseal_cursor(&self, scope_tag: &str) -> anyhow::Result<i64>;
    /// Candidate rows with `id > after_id`, ascending, at most `limit` (reader connection).
    fn sealed_candidates(&self, after_id: i64, limit: usize) -> anyhow::Result<Vec<SealedRow>>;
    /// One write transaction: re-read `ids`, set blocked rows aside, apply `transform`, verify bound
    /// receipts, update changed rows (content, content_hash, raw_payload_json), rebind, upsert the cursor to
    /// `min(max(ids), cursor_cap)`. A `ResealStop` rolls everything back and is returned inside `anyhow::Error`.
    fn reseal_rows(
        &self,
        scope_tag: &str,
        ids: &[i64],
        cursor_cap: Option<i64>,
        transform: &ResealTransform<'_>,
    ) -> anyhow::Result<ChunkOutcome>;
    /// Upsert the cursor alone (a page with no row of this scope and nothing blocked).
    fn set_reseal_cursor(&self, scope_tag: &str, after_id: i64) -> anyhow::Result<()>;
}
