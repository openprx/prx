//! The drain of the transcript-index purge queue (see "Purge queue" in
//! `transcript_index.rs`): short write transactions that remove the queued
//! index entries of deleted or blanked rows.
//!
//! # One drainer, bounded in request paths
//!
//! A database has one drainer at a time ([`PurgeDrain`], shared by every view
//! of its pool), so two drains never take turns on the writer and double its
//! duty cycle.
//!
//! A request path drains with a deadline ([`drain`] with `Some`): it waits for
//! the drainer slot and removes entries until the queue is empty or the
//! deadline passes. When entries remain, [`drain_in_background`] hands the rest
//! to one background thread, which drains without a deadline, then truncates
//! the WAL and finishes the pending rf scrub. The caller reports its work as
//! pending (an erasure answers `history_pending`, a scrub keeps its mark), and
//! a retry finds the queue empty once the background drain is done. While the
//! background drain runs, a request path does not wait for it: it removes
//! nothing and reports the queue as not empty at once.
//!
//! A large erase therefore answers within its budget instead of after the whole
//! drain, the gateway starts while a queue left by an earlier process drains,
//! and every entry is still removed: the queue is durable, a background drain
//! always finishes, and the next start resumes one that a stop interrupted.

use super::erasure_pool::MemoryPool;
use super::transcript_index::{INDEX_TABLE, PURGE_TABLE, indexed, purge_pending};
use crate::runtime::sqlite_pool::begin_immediate;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// Most queue rows one drain transaction removes.
const DRAIN_MAX_ROWS: usize = 64;

/// The duration one drain transaction aims at. The next chunk takes as many
/// rows as fit this duration at the last chunk's cost per row (at most twice
/// the last chunk, at least one row), so a chunk stays far below the 250 ms
/// writer-hold target even when the per-row cost of an FTS5 `secure-delete`
/// varies between rows (a few to about a hundred milliseconds).
const DRAIN_TARGET: Duration = Duration::from_millis(40);

/// Shortest and longest pause between two drain chunks (the last chunk's
/// duration within these bounds, the rule of the fill), so other writers find
/// the lock free at least half of the time.
const MIN_DRAIN_PAUSE: Duration = Duration::from_millis(10);
const MAX_DRAIN_PAUSE: Duration = Duration::from_millis(250);

/// The pace of the background drain (no deadline, never on a request path):
/// longer chunks and shorter pauses, so the writer works about 80% of the
/// time instead of half. The cost per row of a `secure-delete` does not fall
/// with the chunk size (about 2.7 ms per row at 8 to 4,096 rows per chunk on a
/// 300k-row store), so the duty cycle is what sets the drain speed. A chunk
/// still aims far below the 500 ms writer bound, and other writers find the
/// lock free between chunks. The target leaves room under the 250 ms writer
/// bound for a chunk whose cost per row is about three times the last chunk's
/// (the sizing follows the last chunk, so it cannot foresee a jump; a chunk of
/// 120 ms overran to 375 ms on a loaded host).
const BACKGROUND_TARGET: Duration = Duration::from_millis(75);
const BACKGROUND_MAX_ROWS: usize = 512;
const BACKGROUND_MIN_PAUSE: Duration = Duration::from_millis(20);
const BACKGROUND_MAX_PAUSE: Duration = Duration::from_millis(100);

/// Chunk target, chunk cap and pause rule of one drain.
#[derive(Clone, Copy)]
struct Pace {
    target: Duration,
    max_rows: usize,
    min_pause: Duration,
    max_pause: Duration,
    /// The pause is the chunk's duration divided by this, within the bounds.
    pause_divisor: u32,
}

impl Pace {
    /// A request path drains as before; a drain without a deadline runs in the
    /// background and takes the background pace.
    const fn for_deadline(deadline: Option<Instant>) -> Self {
        if deadline.is_some() {
            Self {
                target: DRAIN_TARGET,
                max_rows: DRAIN_MAX_ROWS,
                min_pause: MIN_DRAIN_PAUSE,
                max_pause: MAX_DRAIN_PAUSE,
                pause_divisor: 1,
            }
        } else {
            Self {
                target: BACKGROUND_TARGET,
                max_rows: BACKGROUND_MAX_ROWS,
                min_pause: BACKGROUND_MIN_PAUSE,
                max_pause: BACKGROUND_MAX_PAUSE,
                pause_divisor: 4,
            }
        }
    }

    fn pause(self, duration: Duration) -> Duration {
        (duration / self.pause_divisor).clamp(self.min_pause, self.max_pause)
    }
}

/// How long a non-erasure write drains after its commit before it hands the
/// rest to the background drain.
const FOREGROUND_BUDGET: Duration = Duration::from_secs(4);

/// How long the background drain waits for readers when it truncates the WAL
/// after the queue is empty (the scrub budget).
const WAL_BUDGET: Duration = Duration::from_secs(4);

/// The statements of one drain chunk, per queue row: remove the queued text
/// from the index, index the row again if it still exists (a blanked row keeps
/// an empty document; a deleted row inserts nothing), then drop the queue row.
static PURGE_READ_SQL: LazyLock<String> =
    LazyLock::new(|| format!("SELECT row_id, content FROM {PURGE_TABLE} ORDER BY row_id LIMIT ?1"));
static PURGE_DELETE_SQL: LazyLock<String> =
    LazyLock::new(|| format!("INSERT INTO {INDEX_TABLE}({INDEX_TABLE}, rowid, content) VALUES ('delete', ?1, ?2)"));
static PURGE_REINDEX_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "INSERT INTO {INDEX_TABLE}(rowid, content) SELECT id, {} FROM message_events WHERE id = ?1",
        indexed("content")
    )
});
static PURGE_POP_SQL: LazyLock<String> = LazyLock::new(|| format!("DELETE FROM {PURGE_TABLE} WHERE row_id = ?1"));
static PURGE_ANY_SQL: LazyLock<String> = LazyLock::new(|| format!("SELECT EXISTS(SELECT 1 FROM {PURGE_TABLE})"));

/// The drainer state of one database.
#[derive(Default)]
pub(super) struct PurgeDrain {
    /// Held by the drain that is removing entries.
    slot: Mutex<()>,
    /// Whether a background drain thread is running.
    background: AtomicBool,
}

impl PurgeDrain {
    /// Whether a background drain thread is running.
    pub(super) fn background_running(&self) -> bool {
        self.background.load(Ordering::Acquire)
    }
}

/// What one [`drain`] call did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Drained {
    /// Queue rows this call removed.
    pub(super) removed: u64,
    /// Whether this call saw the queue empty when it ended.
    pub(super) empty: bool,
}

/// Remove queued index entries in short write transactions until the queue is
/// empty or `deadline` passes (`None`: no deadline, the drain always
/// finishes). Logs counts and durations only.
///
/// Each transaction takes up to `k` queue rows: `k` starts at one, and after
/// each chunk it is the number of rows that fit [`DRAIN_TARGET`] at that
/// chunk's cost per row, at most twice the last `k` and [`DRAIN_MAX_ROWS`],
/// at least one (the cost is in the commit, so the duration includes it). The
/// writer is released and the thread sleeps for the chunk's duration within
/// [`MIN_DRAIN_PAUSE`] and [`MAX_DRAIN_PAUSE`] between chunks. Without a
/// deadline (the background drain) the same rule runs at the background pace
/// ([`BACKGROUND_TARGET`], [`BACKGROUND_MAX_ROWS`], a quarter of the chunk's
/// duration within [`BACKGROUND_MIN_PAUSE`] and [`BACKGROUND_MAX_PAUSE`]). A chunk that
/// leaves the queue empty returns at once. The queue rows are removed with
/// `secure_delete` on, so their pages are overwritten.
///
/// With a deadline, the call waits for the drainer slot until the deadline;
/// while a background drain runs it does not wait and returns `empty: false`
/// unless it gets the slot at once.
///
/// Blocking: run it on a blocking thread.
pub(super) fn drain(pool: &MemoryPool, deadline: Option<Instant>) -> anyhow::Result<Drained> {
    let state = pool.purge_drain();
    let _slot = match deadline {
        None => state.slot.lock(),
        Some(deadline) => {
            let slot = if state.background_running() {
                state.slot.try_lock()
            } else {
                state.slot.try_lock_until(deadline)
            };
            let Some(slot) = slot else {
                return Ok(Drained {
                    removed: 0,
                    empty: false,
                });
            };
            slot
        }
    };
    let pace = Pace::for_deadline(deadline);
    let started = Instant::now();
    let mut removed: u64 = 0;
    let mut chunks: u64 = 0;
    let mut k: usize = 1;
    let empty = loop {
        let chunk_started = Instant::now();
        let (count, empty) = {
            let guard = pool.write();
            if !purge_pending(&guard)? {
                break true;
            }
            let tx = begin_immediate(&guard)?;
            let rows: Vec<(i64, String)> = {
                let mut stmt = tx.prepare_cached(&PURGE_READ_SQL)?;
                let limit = i64::try_from(k).unwrap_or(1);
                stmt.query_map([limit], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (row_id, text) in &rows {
                tx.execute(&PURGE_DELETE_SQL, rusqlite::params![row_id, text])?;
                tx.execute(&PURGE_REINDEX_SQL, [row_id])?;
                tx.execute(&PURGE_POP_SQL, [row_id])?;
            }
            let empty = !tx.query_row(&PURGE_ANY_SQL, [], |row| row.get::<_, bool>(0))?;
            tx.commit()?;
            (rows.len(), empty)
        };
        let duration = chunk_started.elapsed();
        removed = removed.saturating_add(u64::try_from(count).unwrap_or(0));
        chunks = chunks.saturating_add(1);
        if empty || count == 0 {
            break true;
        }
        k = next_chunk_rows(k, count, duration, pace);
        let pause = pace.pause(duration);
        if deadline.is_some_and(|deadline| Instant::now() + pause >= deadline) {
            break false;
        }
        std::thread::sleep(pause);
    };
    if removed > 0 {
        let elapsed_ms: u64 = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if empty {
            tracing::info!(
                rows = removed,
                chunks,
                elapsed_ms,
                "transcript index purge queue drained"
            );
        } else {
            tracing::info!(
                rows = removed,
                chunks,
                elapsed_ms,
                "transcript index purge drain reached its deadline; the rest drains in the background"
            );
        }
    }
    Ok(Drained { removed, empty })
}

/// The row count of the next chunk: as many rows as fit the pace's target at
/// the cost per row of the last chunk (`count` rows in `duration`), at most
/// twice the last `k` and the pace's cap, at least one.
fn next_chunk_rows(k: usize, count: usize, duration: Duration, pace: Pace) -> usize {
    let count = u128::try_from(count.max(1)).unwrap_or(1);
    let per_row = (duration.as_micros() / count).max(1);
    let fit = usize::try_from(pace.target.as_micros() / per_row).unwrap_or(pace.max_rows);
    fit.clamp(1, k.saturating_mul(2).min(pace.max_rows))
}

/// Start the background drain of this database unless one runs. It drains
/// without a deadline, then truncates the WAL and finishes a pending rf scrub.
/// A failed drain is logged; the next scrub, delete or start retries it.
pub(super) fn drain_in_background(pool: &MemoryPool) {
    let state = Arc::clone(pool.purge_drain());
    if state.background.swap(true, Ordering::AcqRel) {
        return;
    }
    let pool = pool.without_origin();
    let thread_state = Arc::clone(&state);
    let spawned = crate::runtime::blocking::spawn_detached_thread("prx-fts-purge", move || {
        background_drain(&pool, &thread_state);
    });
    if let Err(error) = spawned {
        state.background.store(false, Ordering::Release);
        tracing::warn!(
            error_kind = ?error.kind(),
            "transcript index background purge could not start; the next scrub retries"
        );
    }
}

fn background_drain(pool: &MemoryPool, state: &PurgeDrain) {
    loop {
        match drain(pool, None) {
            Ok(_) => finish_scrub(pool),
            Err(error) => {
                state.background.store(false, Ordering::Release);
                tracing::warn!(
                    error = %crate::agent::diagnostics::error_class(&error),
                    "transcript index background purge failed; the next scrub retries"
                );
                return;
            }
        }
        state.background.store(false, Ordering::Release);
        // A drain that reached its deadline while this thread was finishing saw
        // it still running and started none: look once more.
        let pending = purge_pending(&pool.write()).unwrap_or(false);
        if !pending || state.background.swap(true, Ordering::AcqRel) {
            return;
        }
    }
}

/// After the queue is empty: truncate the WAL (an erasure's removed rows and
/// queue rows leave it), then finish the rf scrub whose mark waited for the
/// queue. Both are best effort; a reader that holds the WAL leaves them to the
/// next scrub.
fn finish_scrub(pool: &MemoryPool) {
    if let Err(error) = super::memory_impl::truncate_wal(pool, WAL_BUDGET) {
        tracing::debug!(
            error = %crate::agent::diagnostics::error_class(&error),
            "WAL truncation after the background purge did not complete"
        );
    }
    match super::rf_delete::scrub(pool) {
        Ok(true) => {}
        Ok(false) => tracing::debug!("WAL scrub after the background purge waits for a reader"),
        Err(error) => tracing::warn!(
            error = %crate::agent::diagnostics::error_class(&error),
            "deleted content WAL scrub failed after the background purge"
        ),
    }
}

/// Drain after a writer outside the erasure paths committed its row deletes,
/// within `budget`; the rest drains in the background. No WAL truncation, as
/// before the queue existed. A failure is logged and does not fail the
/// operation, whose delete is committed; the next scrub retries.
///
/// Callers drain only when their own transaction deleted or blanked rows (and
/// so queued them): a write that queued nothing must not wait on a drain.
pub(super) fn drain_after_commit(pool: &MemoryPool) {
    match drain(pool, Some(Instant::now() + FOREGROUND_BUDGET)) {
        Ok(drained) if !drained.empty => drain_in_background(pool),
        Ok(_) => {}
        Err(error) => tracing::warn!(
            error = %crate::agent::diagnostics::error_class(&error),
            "transcript index purge after a delete failed; the next scrub retries"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::sqlite::SqliteMemory;

    /// Rows a test queues; enough for several chunks.
    const ROWS: i64 = 40;
    /// The longest a test waits for the background drain.
    const BACKGROUND_WAIT: Duration = Duration::from_secs(60);

    /// A store with a complete index whose `ROWS` rows were deleted, so the
    /// purge queue holds `ROWS` entries.
    async fn queued_store() -> (tempfile::TempDir, SqliteMemory) {
        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let memory = SqliteMemory::new_unshared_for_test(dir.path()).expect("test: open store");
        memory
            .warm_transcript_index_impl()
            .await
            .expect("test: build the index");
        {
            let conn = memory.pool.write();
            for n in 0..ROWS {
                conn.execute(
                    "INSERT INTO message_events(event_id,workspace_id,owner_id,source,run_id,role,event_type,content,created_at,updated_at)
                     VALUES(?1,'prx_workspace','prx_owner','cli','prx_run','user','message.created',?2,'0','0')",
                    rusqlite::params![format!("purge-{n}"), format!("purgeword{n} erased transcript text")],
                )
                .expect("test: insert a row");
            }
            conn.execute("DELETE FROM message_events WHERE event_id LIKE 'purge-%'", [])
                .expect("test: delete the rows");
        }
        assert_eq!(queue_len(&memory), ROWS, "test setup: every deleted row must be queued");
        (dir, memory)
    }

    fn queue_len(memory: &SqliteMemory) -> i64 {
        memory
            .pool
            .write()
            .query_row(&format!("SELECT count(*) FROM {PURGE_TABLE}"), [], |row| row.get(0))
            .expect("test: count the queue")
    }

    fn index_matches(memory: &SqliteMemory) -> i64 {
        let conn = memory.pool.write();
        conn.execute(
            &format!("INSERT INTO {INDEX_TABLE}({INDEX_TABLE}) VALUES('integrity-check')"),
            [],
        )
        .expect("test: the index must pass its integrity check after the drain");
        conn.query_row(
            &format!("SELECT count(*) FROM {INDEX_TABLE} WHERE {INDEX_TABLE} MATCH 'purgeword'"),
            [],
            |row| row.get(0),
        )
        .expect("test: search the index")
    }

    fn wait_for_background(memory: &SqliteMemory) {
        let started = Instant::now();
        while memory.pool.purge_drain().background_running() {
            assert!(
                started.elapsed() < BACKGROUND_WAIT,
                "the background drain did not finish within {BACKGROUND_WAIT:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn next_chunk_follows_the_cost_per_row() {
        let request = Pace::for_deadline(Some(Instant::now()));
        assert_eq!(
            next_chunk_rows(1, 1, Duration::from_millis(1), request),
            2,
            "a cheap chunk at most doubles"
        );
        assert_eq!(
            next_chunk_rows(32, 32, Duration::from_millis(32), request),
            40,
            "1 ms per row fits 40 rows"
        );
        assert_eq!(
            next_chunk_rows(64, 64, Duration::from_millis(640), request),
            4,
            "10 ms per row fits 4 rows"
        );
        assert_eq!(
            next_chunk_rows(4, 4, Duration::from_millis(400), request),
            1,
            "a slow row still drains one"
        );
        assert_eq!(
            next_chunk_rows(64, 64, Duration::ZERO, request),
            DRAIN_MAX_ROWS,
            "the cap holds"
        );
    }

    #[tokio::test]
    async fn drain_without_deadline_empties_the_queue_and_the_index() {
        let (_dir, memory) = queued_store().await;
        let drained = drain(&memory.pool, None).expect("test: drain");
        assert_eq!(
            drained,
            Drained {
                removed: u64::try_from(ROWS).expect("test: row count"),
                empty: true
            },
            "an undeadlined drain removes every queued entry"
        );
        assert_eq!(queue_len(&memory), 0, "the queue must be empty");
        assert_eq!(index_matches(&memory), 0, "deleted rows must not match in the index");
    }

    #[tokio::test]
    async fn a_drain_past_its_deadline_hands_the_rest_to_the_background() {
        let (_dir, memory) = queued_store().await;
        let drained = drain(&memory.pool, Some(Instant::now())).expect("test: bounded drain");
        assert!(
            !drained.empty,
            "a drain whose deadline passed must report the queue as not empty"
        );
        assert!(queue_len(&memory) > 0, "entries remain for the background drain");
        drain_in_background(&memory.pool);
        wait_for_background(&memory);
        assert_eq!(queue_len(&memory), 0, "the background drain must empty the queue");
        assert_eq!(
            index_matches(&memory),
            0,
            "deleted rows must not match after the background drain"
        );
    }

    #[tokio::test]
    async fn a_bounded_drain_does_not_wait_while_the_background_drain_holds_the_slot() {
        let (_dir, memory) = queued_store().await;
        let state = Arc::clone(memory.pool.purge_drain());
        let slot = state.slot.lock();
        state.background.store(true, Ordering::Release);
        let started = Instant::now();
        let drained = drain(&memory.pool, Some(Instant::now() + Duration::from_secs(30))).expect("test: drain");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a request-path drain must not wait for a running background drain"
        );
        assert_eq!(
            drained,
            Drained {
                removed: 0,
                empty: false
            },
            "it removes nothing and reports pending"
        );
        state.background.store(false, Ordering::Release);
        drop(slot);
    }

    #[tokio::test]
    async fn truncate_wal_is_pending_while_the_queue_drains_in_the_background() {
        let (_dir, memory) = queued_store().await;
        let result = super::super::memory_impl::truncate_wal(&memory.pool, Duration::ZERO);
        assert!(
            result.is_err(),
            "a truncation whose purge did not finish must be pending, never complete"
        );
        wait_for_background(&memory);
        assert_eq!(queue_len(&memory), 0, "the background drain must empty the queue");
        super::super::memory_impl::truncate_wal(&memory.pool, Duration::from_secs(4))
            .expect("test: the retry completes once the queue is empty");
    }
}
