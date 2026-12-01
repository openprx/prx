//! Attribute writes at the single SQLite writer boundary, including blocking
//! workers. TEMP triggers update the durable index in the data transaction.

use crate::memory::erasure::{ErasureOrigin, ErasureStore};
use crate::runtime::sqlite_pool::{SqliteConnectionPool, SqliteWriteGuard, begin_immediate};
use parking_lot::Mutex;
use rusqlite::{OptionalExtension, params};
use std::{
    ops::{Deref, DerefMut},
    sync::Arc,
    time::Instant,
};

const TABLES: &[&str] = &[
    "memories",
    "embedding_cache",
    "conversation_turns",
    "message_events",
    "ingress_recovery",
    "recovery_attestations",
    "memory_events",
    "memory_drafts",
    "memory_trash",
    "chat_profiles",
    "memory_links",
    "retrieval_traces",
    "compaction_runs",
    "ramflux_blobs",
];

pub(super) fn init_schema(conn: &rusqlite::Connection) -> anyhow::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS ramflux_erase_index (
        account TEXT NOT NULL, conversation TEXT NOT NULL, message TEXT NOT NULL,
        table_name TEXT NOT NULL, record_rowid INTEGER NOT NULL,
        PRIMARY KEY(account,conversation,message,table_name,record_rowid));
     CREATE INDEX IF NOT EXISTS ramflux_erase_origin ON ramflux_erase_index(account,conversation,message);
     CREATE INDEX IF NOT EXISTS ramflux_erase_record ON ramflux_erase_index(table_name,record_rowid);
     CREATE TABLE IF NOT EXISTS ramflux_tombstones (
        account TEXT NOT NULL, conversation TEXT NOT NULL, message TEXT NOT NULL,
        sealed INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(account,conversation,message));
     CREATE TABLE IF NOT EXISTS ramflux_blobs (
        id INTEGER PRIMARY KEY, account TEXT NOT NULL, conversation TEXT NOT NULL,
        kind TEXT NOT NULL, object_key TEXT NOT NULL, bytes BLOB NOT NULL,
        UNIQUE(account,conversation,kind,object_key));
     CREATE INDEX IF NOT EXISTS ramflux_blobs_account_kind ON ramflux_blobs(account,kind,id);",
    )?;
    super::agent_registry::add_scope_column(conn, "ramflux_blobs")?;
    Ok(())
}

pub(super) struct MemoryPool {
    raw: Arc<SqliteConnectionPool>,
    active: Arc<Mutex<Option<ErasureOrigin>>>,
    origin: Option<ErasureOrigin>,
    /// The database's one transcript-index purge drainer (see `purge_drain`),
    /// shared by every view of this pool.
    purge: Arc<super::purge_drain::PurgeDrain>,
}

impl MemoryPool {
    pub fn new(raw: Arc<SqliteConnectionPool>) -> anyhow::Result<Self> {
        let active = Arc::new(Mutex::new(None::<ErasureOrigin>));
        {
            let conn = raw.write();
            let context = Arc::clone(&active);
            conn.create_scalar_function(
                "ramflux_origin",
                1,
                rusqlite::functions::FunctionFlags::SQLITE_UTF8 | rusqlite::functions::FunctionFlags::SQLITE_INNOCUOUS,
                move |ctx| {
                    let origin = context.lock();
                    Ok(origin.as_ref().map(|origin| match ctx.get::<i64>(0) {
                        Ok(0) => origin.account.clone(),
                        Ok(1) => origin.conversation.clone(),
                        _ => origin.message.clone(),
                    }))
                },
            )?;
            for table in TABLES {
                install_table_triggers(&conn, table)?;
            }
        }
        Ok(Self {
            raw,
            active,
            origin: None,
            purge: Arc::default(),
        })
    }

    /// The purge drainer state of this database.
    pub const fn purge_drain(&self) -> &Arc<super::purge_drain::PurgeDrain> {
        &self.purge
    }

    pub fn with_origin(&self, origin: ErasureOrigin) -> Self {
        Self {
            raw: Arc::clone(&self.raw),
            active: Arc::clone(&self.active),
            origin: Some(origin),
            purge: Arc::clone(&self.purge),
        }
    }

    /// The same pool with no erasure origin. Its `write` clears the shared
    /// origin slot under the writer lock, so the erase-index trigger of an
    /// UPDATE (`WHEN ramflux_origin(0) IS NOT NULL`) never fires for its
    /// statements: a write through it never moves a row's erase ownership.
    pub fn without_origin(&self) -> Self {
        Self {
            raw: Arc::clone(&self.raw),
            active: Arc::clone(&self.active),
            origin: None,
            purge: Arc::clone(&self.purge),
        }
    }

    /// The same pool writing under the conversation-level owner of its
    /// origin. A row written through it (the chat profile) belongs to the
    /// conversation: no message erase removes it, a conversation or account
    /// erase does. A pool with no origin stays without one.
    pub fn conversation_owned(&self) -> Self {
        Self {
            raw: Arc::clone(&self.raw),
            active: Arc::clone(&self.active),
            origin: self.origin.as_ref().map(ErasureOrigin::conversation_owner),
            purge: Arc::clone(&self.purge),
        }
    }

    #[track_caller]
    pub fn write(&self) -> WriteGuard<'_> {
        let guard = self.raw.write();
        *self.active.lock() = self.origin.clone();
        WriteGuard {
            guard,
            active: &self.active,
        }
    }

    #[track_caller]
    pub fn write_until(&self, deadline: Instant) -> anyhow::Result<WriteGuard<'_>> {
        let guard = self.raw.write_until(deadline)?;
        *self.active.lock() = self.origin.clone();
        Ok(WriteGuard {
            guard,
            active: &self.active,
        })
    }
}

/// The ingress schema is lazy; install its trigger in the creating transaction.
pub(super) fn install_table_triggers(conn: &rusqlite::Connection, table: &str) -> anyhow::Result<()> {
    anyhow::ensure!(TABLES.contains(&table), "invalid indexed table");
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [table],
        |row| row.get(0),
    )?;
    let configured: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_function_list WHERE name='ramflux_origin')",
        [],
        |row| row.get(0),
    )?;
    if !exists || !configured {
        return Ok(());
    }
    let columns = {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        stmt.query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    // Recovery evidence and draft merges can be written by a later turn. The
    // referenced source retains ownership of its derived content and outbox.
    let parents: Vec<(&str, &str, &str, &str)> = match table {
        "message_events" => vec![(
            "message_events",
            "event_id",
            "NEW.causation_event_id",
            "AND e.rowid <> NEW.rowid",
        )],
        "recovery_attestations" => vec![
            ("message_events", "event_id", "NEW.input_event_id", ""),
            ("message_events", "event_id", "NEW.terminal_event_id", ""),
        ],
        "ingress_recovery" => vec![("message_events", "event_id", "NEW.input_event_id", "")],
        "memories" => vec![
            ("message_events", "event_id", "NEW.source_event_id", ""),
            ("memory_drafts", "key", "NEW.key", "AND e.content=NEW.content"),
            ("memory_trash", "memory_key", "NEW.key", "AND e.content=NEW.content"),
        ],
        "memory_drafts" => vec![("message_events", "event_id", "NEW.source_event_id", "")],
        "memory_trash" => vec![("memories", "key", "NEW.memory_key", "AND e.content=NEW.content")],
        "memory_events" => vec![
            (
                "message_events",
                "event_id",
                "NEW.subject_id",
                "AND NEW.subject_table='message_events'",
            ),
            ("memories", "id", "NEW.subject_id", "AND NEW.subject_table='memories'"),
            (
                "memory_drafts",
                "draft_id",
                "NEW.subject_id",
                "AND NEW.subject_table='memory_drafts'",
            ),
        ],
        _ => Vec::new(),
    };
    let inherit = parents
        .iter()
        .map(|(parent, id, reference, extra)| {
            format!(
                "INSERT INTO ramflux_erase_index(account,conversation,message,table_name,record_rowid)
         SELECT i.account,i.conversation,i.message,'{table}',NEW.rowid
         FROM ramflux_erase_index i JOIN {parent} e ON e.rowid=i.record_rowid
         WHERE i.table_name='{parent}' AND e.{id}={reference} AND i.account=ramflux_origin(0) AND i.conversation=ramflux_origin(1) {extra}
         ON CONFLICT(account,conversation,message,table_name,record_rowid) DO NOTHING;"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    for operation in ["INSERT", "UPDATE"] {
        let mut changed: Vec<_> = [
            "content",
            "raw_payload_json",
            "payload_json",
            "bytes",
            "summary",
            "title",
            "purpose",
            "notes",
            "tags_json",
            "chat_kind",
            "capsule_json",
            "key",
        ]
        .into_iter()
        .filter(|column| columns.iter().any(|name| name == column))
        .map(str::to_owned)
        .collect();
        if operation == "UPDATE" && table == "recovery_attestations" {
            changed.push("terminal_event_id".to_owned());
        }
        if operation == "UPDATE" && changed.is_empty() {
            continue;
        }
        let operation_sql = if operation == "UPDATE" {
            format!("UPDATE OF {}", changed.join(","))
        } else {
            operation.to_owned()
        };
        // An unscoped insert can reuse the rowid of an already-forgotten scoped
        // row. Clear stale ownership before deciding whether the new row has
        // a message origin. Keep unscoped metadata updates from stealing it.
        let when = if operation == "INSERT" {
            ""
        } else {
            "WHEN ramflux_origin(0) IS NOT NULL"
        };
        conn.execute_batch(&format!(
            "CREATE TEMP TRIGGER IF NOT EXISTS ramflux_index_{table}_{operation} AFTER {operation_sql} ON main.{table}
             {when} BEGIN
             SELECT CASE WHEN EXISTS(SELECT 1 FROM ramflux_tombstones
               WHERE account=ramflux_origin(0) AND conversation=ramflux_origin(1)
                 AND message=ramflux_origin(2) AND sealed=1)
               THEN RAISE(ABORT,'message has been erased') END;
             DELETE FROM ramflux_erase_index WHERE table_name='{table}' AND record_rowid=NEW.rowid;
             INSERT INTO ramflux_erase_index(account,conversation,message,table_name,record_rowid)
             SELECT ramflux_origin(0),ramflux_origin(1),ramflux_origin(2),'{table}',NEW.rowid
             WHERE ramflux_origin(0) IS NOT NULL;
             {inherit}
             END;"
        ))?;
    }
    Ok(())
}

/// The erase-index rows of one origin, read without trusting their values.
struct IndexRows {
    /// Rows naming an existing indexed table and an integer rowid.
    rows: Vec<(String, i64)>,
    /// The other rows, kept and logged without their values.
    skipped: Vec<SkippedRow>,
}

/// What the log says of a skipped index row.
struct SkippedRow {
    /// The indexed table it names, or `unknown`.
    table: &'static str,
    /// The stored table name when it is not an indexed table (logged only
    /// as a length and digest), else empty.
    raw_table: String,
    /// Its rowid when that is an integer.
    rowid: Option<i64>,
}

fn index_rows(conn: &rusqlite::Connection, origin: &ErasureOrigin) -> anyhow::Result<IndexRows> {
    use rusqlite::types::Value;
    let raw = {
        let mut stmt = conn.prepare(
            "SELECT table_name,record_rowid FROM ramflux_erase_index WHERE account=?1 AND conversation=?2 AND message=?3",
        )?;
        stmt.query_map(params![origin.account, origin.conversation, origin.message], |row| {
            Ok((row.get::<_, Value>(0)?, row.get::<_, Value>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    // A lazily created table (the ingress schema) may not exist yet.
    let mut present = std::collections::HashMap::<&'static str, bool>::new();
    let mut rows = Vec::with_capacity(raw.len());
    let mut skipped = Vec::new();
    for (table, rowid) in raw {
        let known = match &table {
            Value::Text(name) => TABLES.iter().copied().find(|known| *known == name.as_str()),
            _ => None,
        };
        let usable = match (known, &rowid) {
            (Some(name), Value::Integer(id)) => {
                let exists = match present.get(name) {
                    Some(exists) => *exists,
                    None => {
                        let exists: bool = conn.query_row(
                            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                            [name],
                            |row| row.get(0),
                        )?;
                        present.insert(name, exists);
                        exists
                    }
                };
                exists.then_some((name.to_owned(), *id))
            }
            _ => None,
        };
        match usable {
            Some(row) => rows.push(row),
            None => skipped.push(SkippedRow {
                table: known.unwrap_or("unknown"),
                raw_table: match (known, table) {
                    (None, Value::Text(name)) => name,
                    _ => String::new(),
                },
                rowid: match rowid {
                    Value::Integer(id) => Some(id),
                    _ => None,
                },
            }),
        }
    }
    Ok(IndexRows { rows, skipped })
}

impl Deref for MemoryPool {
    type Target = SqliteConnectionPool;
    fn deref(&self) -> &Self::Target {
        &self.raw
    }
}

pub(super) struct WriteGuard<'a> {
    guard: SqliteWriteGuard<'a>,
    active: &'a Mutex<Option<ErasureOrigin>>,
}
impl Deref for WriteGuard<'_> {
    type Target = rusqlite::Connection;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}
impl DerefMut for WriteGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}
impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        *self.active.lock() = None;
    }
}

impl ErasureStore for MemoryPool {
    fn put_blob(&self, origin: &ErasureOrigin, kind: &str, key: &str, bytes: &[u8]) -> anyhow::Result<()> {
        let view = self.with_origin(origin.clone());
        let guard = view.write();
        let conn: &rusqlite::Connection = &guard;
        conn.execute(
            "INSERT INTO ramflux_blobs(account,conversation,kind,object_key,bytes) VALUES(?1,?2,?3,?4,?5)
                      ON CONFLICT(account,conversation,kind,object_key) DO UPDATE SET bytes=excluded.bytes",
            params![origin.account, origin.conversation, kind, key, bytes],
        )?;
        Ok(())
    }
    fn put_blob_if_absent(&self, origin: &ErasureOrigin, kind: &str, key: &str, bytes: &[u8]) -> anyhow::Result<bool> {
        let view = self.with_origin(origin.clone());
        let guard = view.write();
        let conn: &rusqlite::Connection = &guard;
        // DO NOTHING runs no UPDATE, so the index trigger never moves the
        // owner; the INSERT trigger indexes the first owner in this statement.
        let inserted = conn.execute(
            "INSERT INTO ramflux_blobs(account,conversation,kind,object_key,bytes) VALUES(?1,?2,?3,?4,?5)
                      ON CONFLICT(account,conversation,kind,object_key) DO NOTHING",
            params![origin.account, origin.conversation, kind, key, bytes],
        )?;
        Ok(inserted > 0)
    }
    fn get_blob(&self, account: &str, conversation: &str, kind: &str, key: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(self
            .read()?
            .connection()?
            .query_row(
                "SELECT bytes FROM ramflux_blobs WHERE account=?1 AND conversation=?2 AND kind=?3 AND object_key=?4",
                params![account, conversation, kind, key],
                |row| row.get(0),
            )
            .optional()?)
    }
    fn list_blobs(&self, account: &str, conversation: &str, kind: &str) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
        let reader = self.read()?;
        let conn = reader.connection()?;
        let mut stmt = conn.prepare(
            "SELECT object_key,bytes FROM ramflux_blobs WHERE account=?1 AND conversation=?2 AND kind=?3 ORDER BY id",
        )?;
        Ok(stmt
            .query_map(params![account, conversation, kind], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    fn list_blobs_of_kind(&self, account: &str, kind: &str) -> anyhow::Result<Vec<(String, String, Vec<u8>)>> {
        let reader = self.read()?;
        let conn = reader.connection()?;
        let mut stmt = conn.prepare(
            "SELECT conversation,object_key,bytes FROM ramflux_blobs WHERE account=?1 AND kind=?2 ORDER BY id",
        )?;
        Ok(stmt
            .query_map(params![account, kind], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    fn remove_blob(&self, account: &str, conversation: &str, kind: &str, key: &str) -> anyhow::Result<()> {
        let guard = self.write();
        let conn: &rusqlite::Connection = &guard;
        conn.execute(
            "DELETE FROM ramflux_blobs WHERE account=?1 AND conversation=?2 AND kind=?3 AND object_key=?4",
            params![account, conversation, kind, key],
        )?;
        Ok(())
    }
    fn begin_delete(&self, origin: &ErasureOrigin) -> anyhow::Result<()> {
        let guard = self.write();
        let conn: &rusqlite::Connection = &guard;
        conn.execute(
            "INSERT OR IGNORE INTO ramflux_tombstones(account,conversation,message) VALUES(?1,?2,?3)",
            params![origin.account, origin.conversation, origin.message],
        )?;
        Ok(())
    }
    fn is_deleted(&self, origin: &ErasureOrigin) -> anyhow::Result<bool> {
        Ok(self.read()?.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM ramflux_tombstones WHERE account=?1 AND conversation=?2 AND message=?3)",
            params![origin.account, origin.conversation, origin.message],
            |row| row.get(0),
        )?)
    }
    fn origins(&self, account: &str, conversation: Option<&str>) -> anyhow::Result<Vec<ErasureOrigin>> {
        let reader = self.read()?;
        let conn = reader.connection()?;
        let mut stmt = conn.prepare("SELECT DISTINCT conversation,message FROM ramflux_erase_index WHERE account=?1 AND (?2 IS NULL OR conversation=?2)")?;
        Ok(stmt
            .query_map(params![account, conversation], |row| {
                Ok(ErasureOrigin {
                    account: account.to_owned(),
                    conversation: row.get(0)?,
                    message: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    fn run_ids(&self, origin: &ErasureOrigin) -> anyhow::Result<Vec<String>> {
        let reader = self.read()?;
        let conn = reader.connection()?;
        let mut stmt = conn.prepare(
            "SELECT DISTINCT e.run_id FROM message_events e
            JOIN ramflux_erase_index i ON i.table_name='message_events' AND i.record_rowid=e.rowid
            WHERE i.account=?1 AND i.conversation=?2 AND i.message=?3 AND e.run_id IS NOT NULL",
        )?;
        Ok(stmt
            .query_map(params![origin.account, origin.conversation, origin.message], |row| {
                row.get(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    fn erase_rows(&self, origin: &ErasureOrigin) -> anyhow::Result<()> {
        let conn = self.write();
        let tx = begin_immediate(&conn)?;
        tx.execute_batch("PRAGMA defer_foreign_keys=ON")?;
        tx.execute(
            "UPDATE ramflux_tombstones SET sealed=1 WHERE account=?1 AND conversation=?2 AND message=?3",
            params![origin.account, origin.conversation, origin.message],
        )?;
        let IndexRows { rows, skipped } = index_rows(&tx, origin)?;
        // A row this erase cannot act on is kept and logged without content;
        // the rest of the origin is erased.
        for (index, row) in skipped.iter().enumerate() {
            let skipped: usize = index + 1;
            let table: &'static str = row.table;
            tracing::warn!(
                table,
                table_text = %crate::agent::diagnostics::text_class(&row.raw_table),
                rowid = ?row.rowid,
                skipped,
                "ramflux erase index row names no erasable record; skipped and kept"
            );
        }
        // The memories are read while they still exist; their copies in tool
        // results are rewritten after the delete, in this transaction.
        let probes = super::derived_sweep::memory_probes(
            &tx,
            "SELECT workspace_id, owner_id, key, created_at FROM memories WHERE rowid IN (
                SELECT record_rowid FROM ramflux_erase_index
                WHERE account = ?1 AND conversation = ?2 AND message = ?3 AND table_name = 'memories')",
            params![origin.account, origin.conversation, origin.message],
        )?;
        let rebuild_fts = rows.iter().any(|(table, _)| table == "memories");
        for (table, rowid) in rows {
            if table == "memories" {
                super::rf_forget::drop_prefix_rows_of(
                    &tx,
                    "SELECT DISTINCT workspace_id, owner_id FROM memories WHERE rowid = ?1",
                    [rowid],
                )?;
            }
            tx.execute(&format!("DELETE FROM {table} WHERE rowid=?1"), [rowid])?;
        }
        if rebuild_fts {
            // Drop obsolete FTS segments as well as their logical tombstones.
            tx.execute("INSERT INTO memories_fts(memories_fts) VALUES('rebuild')", [])?;
        }
        super::derived_sweep::rewrite_memory_copies(&tx, &probes, &chrono::Utc::now().to_rfc3339())?;
        tx.commit()?;
        Ok(())
    }
    fn finish_delete(&self, origin: &ErasureOrigin) -> anyhow::Result<()> {
        let conn = self.write();
        let tx = begin_immediate(&conn)?;
        tx.execute(
            "UPDATE ramflux_tombstones SET sealed=1 WHERE account=?1 AND conversation=?2 AND message=?3",
            params![origin.account, origin.conversation, origin.message],
        )?;
        // Only the rows the erase acted on go; a skipped row stays for a
        // later repair and never blocks this origin's completion.
        for (table, rowid) in index_rows(&tx, origin)?.rows {
            tx.execute(
                "DELETE FROM ramflux_erase_index
                 WHERE account=?1 AND conversation=?2 AND message=?3 AND table_name=?4 AND record_rowid=?5",
                params![origin.account, origin.conversation, origin.message, table, rowid],
            )?;
        }
        if origin.is_conversation_owner() {
            // A message tombstone fences replayed input forever. The
            // conversation owner only fences writes while its erase runs; a
            // conversation that is added again gets a fresh profile.
            tx.execute(
                "DELETE FROM ramflux_tombstones WHERE account=?1 AND conversation=?2 AND message=?3",
                params![origin.account, origin.conversation, origin.message],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
