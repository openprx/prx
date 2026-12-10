//! The transcript rows of a history erase, removed in bounded transactions
//! ahead of the erase's main transaction.
//!
//! A large session holds most of its rows in `message_events`; deleting them
//! in the main transaction held the writer for seconds on a 300k-row store.
//! While the fences of the erase hold (no write reaches a fenced scope), the
//! rows are deleted here in chunks of at most [`MAX_ROWS`] rows, each its own
//! IMMEDIATE transaction that aims at [`CHUNK_TARGET`]. Each chunk writes the
//! manifest entries of its rows and adds its count to `chunk_counts` of the
//! work row in the same transaction, so a crash or a retry resumes with exact
//! totals. The main transaction then finds only the rest, merges
//! `chunk_counts` into the counts it records with `main_erased = 1`, and runs
//! the listing, manifest and derived-copy rewrites exactly as before.
//!
//! Why the result equals the single-transaction erase:
//!
//! - A chunk deletes only rows the main transaction's predicate selects
//!   (`erase_condition` of `message_events`; a history erase keeps no
//!   `message_events` row), and never a row that another table references
//!   through a foreign key (`ingress_recovery`, `recovery_attestations`):
//!   those rows, and the rows that select by them, stay for the main
//!   transaction. A store with any other table referencing `message_events`
//!   is not chunked at all. So no cascade fires in a chunk, and the deleted
//!   count of a chunk is exactly its rows.
//! - The listing identifiers (run ids, session keys, smallest row id) are read
//!   once, before the first chunk, and saved in the work row; the main
//!   transaction reads them from there.
//! - The derived sweeps never read rows of a fenced scope, and the memory
//!   probes read `memories`, which a chunk does not touch.
//! - The delete triggers of `message_events` (index purge queue, attachment
//!   blanking) depend only on the deleted row and on the fences, which hold
//!   throughout.
use super::{ListingIdentifiers, erase_condition, listing_identifiers, stamped_tables};
use crate::memory::agent_erasure::EraseWork;
use crate::memory::sqlite::SqliteMemory;
use crate::runtime::sqlite_pool::begin_immediate;
use anyhow::Context;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The duration one chunk transaction aims at; the next chunk takes as many
/// rows as fit it at the last chunk's cost per row, at most twice the last
/// chunk and [`MAX_ROWS`]. Far below the 500 ms writer bound.
const CHUNK_TARGET: Duration = Duration::from_millis(100);
/// Rows of the first chunk.
const FIRST_ROWS: usize = 512;
/// Most rows of one chunk.
const MAX_ROWS: usize = 8_192;
/// Shortest and longest pause between two chunks (the last chunk's duration
/// within these bounds), so other writers find the lock free.
const MIN_PAUSE: Duration = Duration::from_millis(20);
const MAX_PAUSE: Duration = Duration::from_millis(200);

/// The tables whose foreign keys to `message_events` a chunk knows: it leaves
/// every row they reference to the main transaction.
const KNOWN_REFERENCES: [&str; 2] = ["ingress_recovery", "recovery_attestations"];

/// Read and save the listing identifiers once, before any row of the erase is
/// deleted. A later call (a retry) keeps the saved value.
fn capture_listing(memory: &SqliteMemory, erase_id: &str, scopes: &str) -> anyhow::Result<()> {
    let conn = memory.pool.write();
    let tx = begin_immediate(&conn)?;
    let saved: Option<String> = tx.query_row(
        "SELECT listing FROM agent_erase_work WHERE erase_id=?1",
        [erase_id],
        |row| row.get(0),
    )?;
    if saved.is_none() {
        let listing = serde_json::to_string(&listing_identifiers(&tx, scopes)?)?;
        tx.execute(
            "UPDATE agent_erase_work SET listing=?2 WHERE erase_id=?1",
            params![erase_id, listing],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// The listing identifiers of the erase for its main transaction: the saved
/// ones, or (no chunked phase ran) the ones read now, before the delete.
pub(super) fn listing_for_main(
    tx: &Connection,
    erase_id: &str,
    scopes: &str,
) -> anyhow::Result<Option<ListingIdentifiers>> {
    let saved: Option<String> = tx
        .query_row(
            "SELECT listing FROM agent_erase_work WHERE erase_id=?1",
            [erase_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    match saved {
        Some(text) => Ok(serde_json::from_str(&text)?),
        None => listing_identifiers(tx, scopes),
    }
}

/// Add the rows the chunks deleted to the counts of the main transaction.
pub(super) fn merge_chunk_counts(
    tx: &Connection,
    erase_id: &str,
    counts: &mut BTreeMap<String, u64>,
) -> anyhow::Result<()> {
    let saved: Option<String> = tx.query_row(
        "SELECT chunk_counts FROM agent_erase_work WHERE erase_id=?1",
        [erase_id],
        |row| row.get(0),
    )?;
    let Some(saved) = saved else {
        return Ok(());
    };
    for (store, count) in serde_json::from_str::<BTreeMap<String, u64>>(&saved)? {
        let total = counts.entry(store).or_default();
        *total = total.checked_add(count).context("erase count overflow")?;
    }
    Ok(())
}

/// Delete the transcript rows of `scopes` in bounded transactions; returns at
/// once when the main transaction already ran or the store is not chunkable.
pub(super) fn delete_transcript(
    memory: &SqliteMemory,
    work: &EraseWork,
    scopes: &str,
    preserve_memories: bool,
) -> anyhow::Result<()> {
    let Some(select) = chunk_select(memory, preserve_memories)? else {
        return Ok(());
    };
    {
        let conn = memory.pool.write();
        let erased: bool = conn.query_row(
            "SELECT main_erased FROM agent_erase_work WHERE erase_id=?1",
            [&work.erase_id],
            |row| row.get(0),
        )?;
        if erased {
            return Ok(());
        }
    }
    capture_listing(memory, &work.erase_id, scopes)?;
    let started = Instant::now();
    let mut rows = FIRST_ROWS;
    let mut total: u64 = 0;
    let mut chunks: u64 = 0;
    loop {
        let chunk_started = Instant::now();
        let deleted = delete_chunk(memory, &work.erase_id, scopes, &select, rows)?;
        let duration = chunk_started.elapsed();
        if deleted == 0 {
            break;
        }
        total = total.saturating_add(u64::try_from(deleted)?);
        chunks = chunks.saturating_add(1);
        if deleted < rows {
            break;
        }
        rows = next_rows(rows, deleted, duration);
        std::thread::sleep(duration.clamp(MIN_PAUSE, MAX_PAUSE));
    }
    if total > 0 {
        let elapsed_ms: u64 = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        tracing::info!(
            rows = total,
            chunks,
            elapsed_ms,
            "history erase removed its transcript rows in chunks"
        );
    }
    Ok(())
}

/// One chunk: the next `rows` rows, their manifest entries and their count, in
/// one transaction. Returns the rows deleted.
fn delete_chunk(
    memory: &SqliteMemory,
    erase_id: &str,
    scopes: &str,
    select: &str,
    rows: usize,
) -> anyhow::Result<usize> {
    let conn = memory.pool.write();
    let tx = begin_immediate(&conn)?;
    let ids: Vec<i64> = {
        let mut statement = tx.prepare_cached(select)?;
        statement
            .query_map(params![scopes, i64::try_from(rows)?], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if ids.is_empty() {
        tx.commit()?;
        return Ok(0);
    }
    let ids_json = serde_json::to_string(&ids)?;
    tx.execute(
        "INSERT OR IGNORE INTO agent_erase_manifest(erase_id,store,record_key)
         SELECT ?2,'message_events',json_array(rowid) FROM message_events WHERE id IN(SELECT value FROM json_each(?1))",
        params![ids_json, erase_id],
    )?;
    let deleted = tx.execute(
        "DELETE FROM message_events WHERE id IN(SELECT value FROM json_each(?1))",
        [&ids_json],
    )?;
    tx.execute(
        "UPDATE agent_erase_work SET chunk_counts=json_set(COALESCE(chunk_counts,'{}'),'$.message_events',
             COALESCE(json_extract(chunk_counts,'$.message_events'),0)+?2)
         WHERE erase_id=?1",
        params![erase_id, i64::try_from(deleted)?],
    )?;
    tx.commit()?;
    Ok(deleted)
}

/// The statement selecting the next chunk's row ids (`?1` scopes, `?2` limit),
/// or `None` when the store is not chunkable: `message_events` carries no
/// scope stamp, or a table this module does not know references it.
fn chunk_select(memory: &SqliteMemory, preserve_memories: bool) -> anyhow::Result<Option<String>> {
    let conn = memory.pool.write();
    let tables = stamped_tables(&conn)?;
    let Some(columns) = tables.get("message_events") else {
        return Ok(None);
    };
    let referencing: Vec<String> = {
        let mut statement = conn.prepare(
            "SELECT DISTINCT m.name FROM sqlite_schema m JOIN pragma_foreign_key_list(m.name) p
             WHERE m.type='table' AND p.\"table\"='message_events' ORDER BY m.name",
        )?;
        statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    if referencing
        .iter()
        .any(|table| !KNOWN_REFERENCES.contains(&table.as_str()))
    {
        return Ok(None);
    }
    let mut sql = format!(
        "SELECT id FROM message_events WHERE ({})",
        erase_condition("message_events", columns, preserve_memories)
    );
    // Uncorrelated `NOT IN` lists: each is built once per chunk, so a large
    // attestation or recovery table is read once, not once per row. The lists
    // hold no NULL (a NULL would make `NOT IN` drop every row).
    if referencing.iter().any(|table| table == "ingress_recovery") {
        sql.push_str(
            " AND event_id NOT IN(SELECT input_event_id FROM ingress_recovery WHERE input_event_id IS NOT NULL
                  UNION ALL SELECT evidence_event_id FROM ingress_recovery WHERE evidence_event_id IS NOT NULL)
              AND id NOT IN(SELECT cursor FROM ingress_recovery WHERE cursor IS NOT NULL)",
        );
    }
    if referencing.iter().any(|table| table == "recovery_attestations") {
        sql.push_str(
            " AND event_id NOT IN(SELECT input_event_id FROM recovery_attestations WHERE input_event_id IS NOT NULL
                  UNION ALL SELECT terminal_event_id FROM recovery_attestations WHERE terminal_event_id IS NOT NULL)",
        );
    }
    // No ORDER BY: any eligible rows will do, and the scope index walk stops
    // at the limit instead of sorting every row of the scopes.
    sql.push_str(" LIMIT ?2");
    Ok(Some(sql))
}

/// Rows of the next chunk: as many as fit [`CHUNK_TARGET`] at the last chunk's
/// cost per row, at most twice the last chunk and [`MAX_ROWS`], at least one.
fn next_rows(rows: usize, deleted: usize, duration: Duration) -> usize {
    let deleted = u128::try_from(deleted.max(1)).unwrap_or(1);
    let per_row = (duration.as_micros() / deleted).max(1);
    let fit = usize::try_from(CHUNK_TARGET.as_micros() / per_row).unwrap_or(MAX_ROWS);
    fit.clamp(1, rows.saturating_mul(2).min(MAX_ROWS))
}
