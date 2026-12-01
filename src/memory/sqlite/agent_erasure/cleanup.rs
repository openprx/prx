//! The disk clean-up that follows a history erase's receipt.
//!
//! When the receipt commits, the erased rows are gone from `message_events`
//! and no query can return their text: the only reader of the transcript index
//! joins it with `message_events` by id (`transcript_search.rs`), and the ids
//! are `AUTOINCREMENT`, so a deleted id is never reused. What is left is
//! residue on disk: the queued index entries of the deleted rows (the purge
//! queue and the index segments) and the WAL frames that held the rows. Both
//! are removed after the receipt, never before it, so a large erase finishes in
//! bounded time: the purge queue drains in the background (one drainer per
//! database, `purge_drain.rs`), which then truncates the WAL and clears the
//! scrub mark the receipt transaction set. A queue left by a stop drains at
//! the next start (`rf_delete::scrub_at_open`).
use crate::memory::sqlite::erasure_pool::MemoryPool;

/// Start removing the erase's residue from disk. `queued`: the purge queue was
/// not empty when the receipt committed (the receipt then says
/// `index_cleanup: "background"`). Never fails the erase: a WAL that a reader
/// still holds keeps the scrub mark for the next scrub or start.
pub(super) fn start(pool: &MemoryPool, queued: bool) {
    if queued {
        crate::memory::sqlite::purge_drain::drain_in_background(pool);
        return;
    }
    match crate::memory::sqlite::rf_delete::scrub(pool) {
        Ok(true) => {}
        Ok(false) => tracing::debug!("history erase WAL scrub waits for a reader; the next scrub finishes it"),
        Err(error) => tracing::warn!(
            error = %crate::agent::diagnostics::error_class(&error),
            "history erase WAL scrub failed; the next scrub or start finishes it"
        ),
    }
}
