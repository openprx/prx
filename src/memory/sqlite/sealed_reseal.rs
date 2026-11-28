//! The SQLite store of the one-time reseal of sealed message rows (the
//! contract is `crate::memory::sealed_rows`).
//!
//! The store holds only an origin-free view of the backend's pool
//! ([`MemoryPool::without_origin`]): no statement it runs can move a row's
//! erase-index ownership or abort on a tombstoned message, whichever view the
//! store was obtained from.
//!
//! One chunk is one `BEGIN IMMEDIATE` transaction on that writer:
//!
//! 1. each id is re-read (rows of a fenced scope and deleted rows are skipped);
//! 2. a row with unsettled recovery work is set aside as blocked and never
//!    handed to the transform: it is referenced by an `ingress_recovery` row
//!    that is not `reconciled`, or bound by a `pending` recovery receipt;
//! 3. the scope's transform judges every other row; a stop rolls back;
//! 4. every receipt that binds a rewritten row is verified against the bytes
//!    before the update; a receipt whose key or authority cannot be loaded rolls
//!    the chunk back ([`ResealStop::RecoveryKeyUnavailable`]); a receipt that
//!    does not verify although its key loads was already unusable and is left
//!    exactly as it is;
//! 5. the rewritten rows are updated (`content`, `content_hash`,
//!    `raw_payload_json`; `updated_at` is kept);
//! 6. the verified receipts are rebound to the new bytes with their own keys
//!    and verified again;
//! 7. the cursor moves to the chunk's largest id, but never to or past a
//!    blocked row (the caller's cap, and a row blocked in this chunk);
//! 8. commit.
//!
//! Nothing is logged here; the pass reports counts.

use super::SqliteMemory;
use super::erasure_pool::MemoryPool;
use super::recovery_authority::{rebind_main_binding, verify_main_binding};
use crate::memory::sealed_rows::{ChunkOutcome, ResealState, ResealStop, ResealTransform, SealedRow, SealedRowStore};
use crate::runtime::sqlite_pool::begin_immediate;
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

/// The sealed format the cursor of this build counts in. A cursor written for
/// an older format reads as 0, so the next pass scans the scope from the start.
const CURSOR_FORMAT: i64 = 2;

/// The per-scope cursor; created on first use, outside the schema stamp.
const CURSOR_TABLE_SQL: &str = "
    CREATE TABLE IF NOT EXISTS sealed_reseal_cursor (
        scope_tag TEXT PRIMARY KEY,
        format    INTEGER NOT NULL,
        after_id  INTEGER NOT NULL
    ) STRICT;";

const CURSOR_TABLE: &str = "sealed_reseal_cursor";

const CURSOR_READ_SQL: &str = "SELECT format, after_id FROM sealed_reseal_cursor WHERE scope_tag = ?1";

/// Moves the cursor forward only (two passes of one scope can interleave); a
/// cursor of an older format is replaced.
const CURSOR_UPSERT_SQL: &str = "INSERT INTO sealed_reseal_cursor(scope_tag, format, after_id) VALUES (?1, ?2, ?3)
    ON CONFLICT(scope_tag) DO UPDATE SET
        after_id = CASE WHEN format < excluded.format THEN excluded.after_id
                        ELSE max(after_id, excluded.after_id) END,
        format = max(format, excluded.format)";

/// Rows whose content may be a sealed record, outside every erasure fence.
const CANDIDATES_SQL: &str = "SELECT id, event_id, idempotency_key, content, raw_payload_json FROM message_events
    WHERE id > ?1
      AND (substr(content, 1, 4) = 'UkYx' OR substr(content, 1, 1) = '{')
      AND NOT EXISTS (SELECT 1 FROM agent_erase_fences f WHERE f.scope_id = message_events.ma_scope_id)
    ORDER BY id LIMIT ?2";

/// The re-read of one chunk row, inside the chunk's transaction.
const ROW_SQL: &str = "SELECT id, event_id, idempotency_key, content, raw_payload_json FROM message_events
    WHERE id = ?1
      AND NOT EXISTS (SELECT 1 FROM agent_erase_fences f WHERE f.scope_id = message_events.ma_scope_id)";

const PENDING_RECEIPT_SQL: &str =
    "SELECT 1 FROM recovery_attestations WHERE state = 'pending' AND (input_event_id = ?1 OR terminal_event_id = ?1)";

const UNRECONCILED_INGRESS_SQL: &str =
    "SELECT 1 FROM ingress_recovery WHERE state <> 'reconciled' AND (input_event_id = ?1 OR evidence_event_id = ?1)";

const UPDATE_SQL: &str =
    "UPDATE message_events SET content = ?2, content_hash = ?3, raw_payload_json = ?4 WHERE id = ?1";

/// The reseal store of one SQLite backend handle.
pub(super) struct SqliteSealedRows {
    /// The only writer of this store: the backend's pool with no erasure origin.
    pool: MemoryPool,
    db_path: PathBuf,
    /// Set once a committed write of this handle created the cursor table.
    cursor_table: AtomicBool,
}

impl SqliteSealedRows {
    /// A store on `pool` with its erasure origin removed, whatever view `pool`
    /// belongs to.
    pub(super) fn new(pool: &MemoryPool, db_path: PathBuf) -> Self {
        Self {
            pool: pool.without_origin(),
            db_path,
            cursor_table: AtomicBool::new(false),
        }
    }

    /// Upsert the cursor of `scope_tag` inside `tx`, creating the table on the
    /// first write of this handle.
    fn upsert_cursor(&self, tx: &Connection, scope_tag: &str, after_id: i64) -> anyhow::Result<()> {
        if !self.cursor_table.load(Ordering::Acquire) {
            tx.execute_batch(CURSOR_TABLE_SQL)?;
        }
        tx.execute(CURSOR_UPSERT_SQL, params![scope_tag, CURSOR_FORMAT, after_id])?;
        Ok(())
    }
}

fn read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SealedRow> {
    Ok(SealedRow {
        id: row.get(0)?,
        event_id: row.get(1)?,
        idempotency_key: row.get(2)?,
        content: row.get(3)?,
        raw_payload_json: row.get(4)?,
    })
}

fn has_table(conn: &Connection, name: &str) -> anyhow::Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )?)
}

/// Whether `event_id` has unsettled recovery work. The two tables are created
/// lazily; a missing one holds nothing.
fn blocked(conn: &Connection, event_id: &str, receipts: bool, ingress: bool) -> anyhow::Result<bool> {
    if receipts
        && conn
            .query_row(PENDING_RECEIPT_SQL, [event_id], |_| Ok(()))
            .optional()?
            .is_some()
    {
        return Ok(true);
    }
    Ok(ingress
        && conn
            .query_row(UNRECONCILED_INGRESS_SQL, [event_id], |_| Ok(()))
            .optional()?
            .is_some())
}

impl SealedRowStore for SqliteSealedRows {
    fn reseal_state(&self, scope_tag: &str) -> Arc<ResealState> {
        type Registry = Mutex<BTreeMap<(PathBuf, String), Weak<ResealState>>>;
        static REGISTRY: OnceLock<Registry> = OnceLock::new();
        // A path that cannot be canonicalised (an in-memory store, a removed
        // directory) cannot be matched with other handles: its pass keeps a
        // state of its own, which only costs it one more tail scan.
        let Ok(path) = std::fs::canonicalize(&self.db_path) else {
            return Arc::new(ResealState::default());
        };
        let mut entries = REGISTRY.get_or_init(Mutex::default).lock();
        entries.retain(|_, state| state.strong_count() > 0);
        let key = (path, scope_tag.to_owned());
        if let Some(state) = entries.get(&key).and_then(Weak::upgrade) {
            return state;
        }
        let state = Arc::new(ResealState::default());
        entries.insert(key, Arc::downgrade(&state));
        state
    }

    fn index_ready(&self) -> anyhow::Result<bool> {
        let reader = self.pool.read()?;
        super::transcript_index::index_triggers_current(reader.connection()?)
    }

    fn reseal_cursor(&self, scope_tag: &str) -> anyhow::Result<i64> {
        let reader = self.pool.read()?;
        let conn = reader.connection()?;
        if !has_table(conn, CURSOR_TABLE)? {
            return Ok(0);
        }
        let stored: Option<(i64, i64)> = conn
            .query_row(CURSOR_READ_SQL, [scope_tag], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        Ok(match stored {
            Some((format, after_id)) if format >= CURSOR_FORMAT => after_id.max(0),
            _ => 0,
        })
    }

    fn sealed_candidates(&self, after_id: i64, limit: usize) -> anyhow::Result<Vec<SealedRow>> {
        let reader = self.pool.read()?;
        let conn = reader.connection()?;
        let mut stmt = conn.prepare_cached(CANDIDATES_SQL)?;
        let rows = stmt
            .query_map(params![after_id, i64::try_from(limit)?], read_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn reseal_rows(
        &self,
        scope_tag: &str,
        ids: &[i64],
        cursor_cap: Option<i64>,
        transform: &ResealTransform<'_>,
    ) -> anyhow::Result<ChunkOutcome> {
        let Some(&largest) = ids.iter().max() else {
            return Ok(ChunkOutcome {
                changed: 0,
                receipts_rebound: 0,
                first_blocked: None,
            });
        };
        let guard = self.pool.write();
        let tx = begin_immediate(&guard)?;
        let receipts = has_table(&tx, "recovery_attestations")?;
        let ingress = has_table(&tx, "ingress_recovery")?;
        let mut first_blocked: Option<i64> = None;
        let mut rewrites = Vec::with_capacity(ids.len());
        for &id in ids {
            let Some(row) = tx.query_row(ROW_SQL, [id], read_row).optional()? else {
                continue;
            };
            if blocked(&tx, &row.event_id, receipts, ingress)? {
                first_blocked = Some(first_blocked.map_or(id, |first| first.min(id)));
                continue;
            }
            match transform(&row) {
                Ok(Some(parts)) => rewrites.push((row, parts)),
                Ok(None) => {}
                Err(stop) => {
                    tx.rollback()?;
                    return Err(stop.into());
                }
            }
        }
        let event_ids: Vec<String> = rewrites.iter().map(|(row, _)| row.event_id.clone()).collect();
        // Receipts are verified against the bytes before the update.
        let binding = verify_main_binding(&tx, &event_ids)?;
        if !binding.key_unusable.is_empty() {
            tx.rollback()?;
            return Err(ResealStop::RecoveryKeyUnavailable.into());
        }
        let mut changed: usize = 0;
        for (row, parts) in &rewrites {
            changed = changed.saturating_add(tx.execute(
                UPDATE_SQL,
                params![
                    row.id,
                    parts.content,
                    SqliteMemory::content_hash(&parts.content),
                    parts.raw_payload_json
                ],
            )?);
        }
        rebind_main_binding(&tx, &binding.verified)?;
        let cap = [cursor_cap, first_blocked.map(|first| first.saturating_sub(1))]
            .into_iter()
            .flatten()
            .min();
        let after_id = cap.map_or(largest, |cap| cap.min(largest));
        self.upsert_cursor(&tx, scope_tag, after_id)?;
        tx.commit()?;
        self.cursor_table.store(true, Ordering::Release);
        Ok(ChunkOutcome {
            changed,
            receipts_rebound: binding.verified.len(),
            first_blocked,
        })
    }

    fn set_reseal_cursor(&self, scope_tag: &str, after_id: i64) -> anyhow::Result<()> {
        let guard = self.pool.write();
        let tx = begin_immediate(&guard)?;
        self.upsert_cursor(&tx, scope_tag, after_id)?;
        tx.commit()?;
        self.cursor_table.store(true, Ordering::Release);
        Ok(())
    }
}
