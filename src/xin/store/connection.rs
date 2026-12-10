use super::rows::deliver_pending_xin_event_outbox;
use crate::config::Config;
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Database paths whose schema was created or checked in this process, keyed
/// by canonical path. A second workspace in the same process (a test, say) has
/// a different key and runs its own check on its first open.
static CHECKED_PATHS: OnceLock<Mutex<BTreeSet<PathBuf>>> = OnceLock::new();

/// Set once the WAL switch has failed, so a persistent failure logs one warning
/// per process instead of one per call.
static WAL_SWITCH_WARNED: AtomicBool = AtomicBool::new(false);

/// Creates or checks the schema unless this process already did it for
/// `db_path`. The path is recorded only after that succeeds, so a failed
/// check runs again on the next call.
fn ensure_schema(conn: &Connection, db_path: &Path) -> Result<()> {
    let key = std::fs::canonicalize(db_path)
        .with_context(|| format!("Failed to resolve xin DB path: {}", db_path.display()))?;
    let checked = CHECKED_PATHS.get_or_init(|| Mutex::new(BTreeSet::new()));
    if checked.lock().contains(&key) {
        return Ok(());
    }
    create_or_check_schema(conn, db_path)?;
    checked.lock().insert(key);
    Ok(())
}

/// Switches the file to WAL and sets `synchronous=NORMAL` on this connection.
/// The switch needs a brief exclusive moment, which the busy handler waits out.
/// If it still fails, the call continues in the current journal mode.
fn enable_wal(conn: &Connection, db_path: &Path) -> Result<()> {
    match conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0)) {
        Ok(mode) if mode.eq_ignore_ascii_case("wal") => {}
        Ok(mode) => warn_wal_once(db_path, &format!("journal mode is {mode}")),
        Err(error) => warn_wal_once(db_path, &error.to_string()),
    }
    conn.execute_batch("PRAGMA synchronous=NORMAL;")
        .context("Failed to set xin DB synchronous mode")
}

fn warn_wal_once(db_path: &Path, reason: &str) {
    if !WAL_SWITCH_WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            path = %db_path.display(),
            "could not switch xin DB to WAL, continuing in current mode: {reason}"
        );
    }
}

/// Schema version of the Xin store (`PRAGMA user_version`).
const SCHEMA_VERSION: i64 = 5;

/// Previous schema version supported via non-destructive in-place migration.
const LEGACY_V4_SCHEMA_VERSION: i64 = 4;

fn table_has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(cols.iter().any(|c| c == column))
}

fn add_xin_column_if_missing(conn: &Connection, table: &str, column: &str, ddl: &str) -> Result<()> {
    if table_has_column(conn, table, column)? {
        return Ok(());
    }
    let sql = format!("ALTER TABLE {table} ADD COLUMN {column} {ddl}");
    conn.execute_batch(&sql)
        .with_context(|| format!("Failed to migrate {table}.{column}"))
}

fn migrate_v4_to_v5(conn: &Connection) -> Result<()> {
    for table in ["xin_tasks", "xin_steps"] {
        for (col, ddl) in [
            ("project_id", "TEXT"),
            ("assignee_session_key", "TEXT"),
            ("manual_claim", "INTEGER NOT NULL DEFAULT 0"),
            ("evidence_json", "TEXT"),
            ("handoff_json", "TEXT"),
        ] {
            add_xin_column_if_missing(conn, table, col, ddl)?;
        }
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_xin_tasks_project
             ON xin_tasks(project_id, manual_claim, status, priority DESC);
         CREATE INDEX IF NOT EXISTS idx_xin_steps_project
             ON xin_steps(project_id, manual_claim, status);",
    )
    .context("Failed to create xin v5 project indexes")?;
    conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
        .context("Failed to bump xin schema version to v5")?;
    Ok(())
}

/// Create the schema on a fresh file, migrate `v4 -> v5` non-destructively,
/// accept the current version, and refuse older unsupported versions.
fn create_or_check_schema(conn: &Connection, db_path: &Path) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    if version != 0 && version != LEGACY_V4_SCHEMA_VERSION {
        return Err(schema_outdated(db_path));
    }
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| -> Result<()> {
        // Another process may have created or migrated the schema while this one waited
        // for the write lock.
        let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version == SCHEMA_VERSION {
            return Ok(());
        }
        if version == LEGACY_V4_SCHEMA_VERSION {
            return migrate_v4_to_v5(conn);
        }
        let xin_tables: i64 = conn.query_row(
            r"SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name LIKE 'xin\_%' ESCAPE '\'",
            [],
            |row| row.get(0),
        )?;
        if version != 0 || xin_tables > 0 {
            return Err(schema_outdated(db_path));
        }
        conn.execute_batch(SCHEMA_SQL)
            .context("Failed to initialize xin schema")?;
        conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
            .context("Failed to record xin schema version")?;
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT").context("Failed to commit xin schema"),
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(error)
        }
    }
}

fn schema_outdated(db_path: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "xin_store_schema_outdated: remove {} and restart (no migration exists)",
        db_path.display()
    )
}

const SCHEMA_SQL: &str =
    "CREATE TABLE xin_job_owners(job_id TEXT PRIMARY KEY, owner_id TEXT, creator_agent TEXT NOT NULL);

         CREATE TABLE xin_tasks (
            version INTEGER NOT NULL DEFAULT 1 CHECK(version > 0),
            id               TEXT PRIMARY KEY,
            owner_id         TEXT,
            topic_id         TEXT,
            parent_task_id   TEXT,
            source_message_event_id TEXT,
            origin_session_key TEXT,
            origin_run_id    TEXT,
            name             TEXT NOT NULL,
            description      TEXT,
            kind             TEXT NOT NULL DEFAULT 'user' CHECK(kind IN ('system', 'user')),
            status           TEXT NOT NULL DEFAULT 'pending'
                CHECK(status IN ('pending', 'running', 'completed', 'failed', 'stale', 'cancelled')),
            priority         INTEGER NOT NULL DEFAULT 1,
            execution_mode   TEXT NOT NULL DEFAULT 'agent_session'
                CHECK(execution_mode IN ('internal', 'agent_session', 'shell')),
            payload          TEXT NOT NULL DEFAULT '',
            recurring        INTEGER NOT NULL DEFAULT 0,
            interval_secs    INTEGER NOT NULL DEFAULT 0,
            created_at       TEXT NOT NULL,
            updated_at       TEXT NOT NULL,
            last_run_at      TEXT,
            next_run_at      TEXT NOT NULL,
            last_status      TEXT,
            last_output      TEXT,
            run_count        INTEGER NOT NULL DEFAULT 0,
            fail_count       INTEGER NOT NULL DEFAULT 0,
            enabled          INTEGER NOT NULL DEFAULT 1,
            approval_grant_json TEXT,
            lease_owner      TEXT,
            lease_epoch      INTEGER NOT NULL DEFAULT 0,
            lease_expires_at TEXT,
            last_heartbeat_at TEXT,
            origin           TEXT,
            created_via      TEXT,
            creator_level    TEXT,
            creator_agent    TEXT,
            context          TEXT NOT NULL DEFAULT 'task',
            deliver          TEXT NOT NULL DEFAULT 'note',
            origin_provider  TEXT,
            origin_model     TEXT,
            project_id       TEXT,
            assignee_session_key TEXT,
            manual_claim     INTEGER NOT NULL DEFAULT 0,
            evidence_json    TEXT,
            handoff_json     TEXT
         );
         CREATE INDEX idx_xin_tasks_next_run ON xin_tasks(next_run_at);
         CREATE INDEX idx_xin_tasks_status ON xin_tasks(status);
         CREATE INDEX idx_xin_tasks_kind ON xin_tasks(kind);
         CREATE UNIQUE INDEX idx_xin_tasks_system_name ON xin_tasks(name) WHERE kind = 'system';
         CREATE INDEX idx_xin_tasks_due ON xin_tasks(enabled, status, next_run_at, priority);
         CREATE INDEX idx_xin_tasks_owner ON xin_tasks(owner_id, status, next_run_at);
         CREATE INDEX idx_xin_tasks_topic ON xin_tasks(topic_id, status, next_run_at);
         CREATE INDEX idx_xin_tasks_parent ON xin_tasks(parent_task_id, id);
         CREATE INDEX idx_xin_tasks_lease ON xin_tasks(status, lease_expires_at);
         CREATE INDEX idx_xin_tasks_lease_owner ON xin_tasks(lease_owner, status);
         CREATE INDEX idx_xin_tasks_project ON xin_tasks(project_id, manual_claim, status, priority DESC);

         CREATE TABLE xin_runs (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            task_id     TEXT NOT NULL,
            started_at  TEXT NOT NULL,
            finished_at TEXT NOT NULL,
            status      TEXT NOT NULL,
            output      TEXT,
            duration_ms INTEGER,
            FOREIGN KEY (task_id) REFERENCES xin_tasks(id) ON DELETE CASCADE
         );
         CREATE INDEX idx_xin_runs_task_id ON xin_runs(task_id);
         CREATE INDEX idx_xin_runs_started_at ON xin_runs(started_at);

         CREATE TABLE xin_task_events (
            id             INTEGER PRIMARY KEY AUTOINCREMENT,
            event_id       TEXT NOT NULL UNIQUE,
            task_id        TEXT NOT NULL,
            workspace_id   TEXT NOT NULL,
            owner_id       TEXT,
            topic_id       TEXT,
            parent_task_id TEXT,
            source_message_event_id TEXT,
            event_type     TEXT NOT NULL,
            status         TEXT,
            payload_json   TEXT,
            created_at     TEXT NOT NULL
         );
         CREATE INDEX idx_xin_task_events_task_id ON xin_task_events(task_id, id);
         CREATE INDEX idx_xin_task_events_owner ON xin_task_events(workspace_id, owner_id, id);
         CREATE INDEX idx_xin_task_events_topic ON xin_task_events(workspace_id, topic_id, id);
         CREATE INDEX idx_xin_task_events_type ON xin_task_events(event_type, id);

         CREATE TABLE xin_event_outbox (
            event_id       TEXT PRIMARY KEY,
            workspace_id   TEXT NOT NULL,
            task_id        TEXT NOT NULL,
            event_type     TEXT NOT NULL,
            payload_json   TEXT NOT NULL,
            created_at     TEXT NOT NULL,
            delivered_at   TEXT,
            attempt_count  INTEGER NOT NULL DEFAULT 0,
            last_error     TEXT
         );
         CREATE INDEX idx_xin_event_outbox_pending ON xin_event_outbox(delivered_at, created_at);

         CREATE TABLE xin_goals (
            version INTEGER NOT NULL DEFAULT 1 CHECK(version > 0),
            id                      TEXT PRIMARY KEY,
            owner_id                TEXT,
            topic_id                TEXT,
            parent_task_id          TEXT,
            source_message_event_id TEXT,
            origin_session_key      TEXT,
            origin_run_id           TEXT,
            name                    TEXT NOT NULL,
            description             TEXT,
            kind                    TEXT NOT NULL DEFAULT 'user' CHECK(kind IN ('system', 'user')),
            status                  TEXT NOT NULL DEFAULT 'pending'
                CHECK(status IN ('pending', 'running', 'completed', 'failed', 'cancelled')),
            priority                INTEGER NOT NULL DEFAULT 1,
            steps_completed         INTEGER NOT NULL DEFAULT 0,
            steps_failed            INTEGER NOT NULL DEFAULT 0,
            steps_total             INTEGER NOT NULL DEFAULT 0,
            default_provider        TEXT,
            default_model           TEXT,
            deliver                 TEXT NOT NULL DEFAULT 'note' CHECK(deliver IN ('note', 'message', 'none')),
            result_recorded_at      TEXT,
            created_at              TEXT NOT NULL,
            updated_at              TEXT NOT NULL,
            completed_at            TEXT,
            final_output            TEXT,
            enabled                 INTEGER NOT NULL DEFAULT 1,
            origin                  TEXT,
            created_via             TEXT,
            creator_level           TEXT,
            creator_agent           TEXT
         );
         CREATE INDEX idx_xin_goals_owner ON xin_goals(owner_id, status);
         CREATE INDEX idx_xin_goals_topic ON xin_goals(topic_id, status);
         CREATE INDEX idx_xin_goals_status ON xin_goals(status, priority DESC);
         CREATE INDEX idx_xin_goals_result_pending ON xin_goals(status) WHERE result_recorded_at IS NULL;

         CREATE TABLE xin_steps (
            id                   TEXT PRIMARY KEY,
            goal_id              TEXT NOT NULL REFERENCES xin_goals(id) ON DELETE CASCADE,
            key                  TEXT NOT NULL,
            position             INTEGER NOT NULL,
            name                 TEXT NOT NULL,
            description          TEXT,
            status               TEXT NOT NULL DEFAULT 'pending'
                CHECK(status IN ('pending', 'claimed', 'running', 'completed', 'failed', 'skipped', 'stale')),
            execution_mode       TEXT NOT NULL DEFAULT 'agent_session'
                CHECK(execution_mode IN ('internal', 'agent_session', 'shell')),
            payload              TEXT NOT NULL DEFAULT '',
            provider             TEXT,
            model                TEXT,
            lease_owner          TEXT,
            lease_epoch          INTEGER NOT NULL DEFAULT 0,
            lease_expires_at     TEXT,
            last_heartbeat_at    TEXT,
            checkpoint_json      TEXT,
            lease_ttl_secs       INTEGER NOT NULL DEFAULT 0,
            attempts             INTEGER NOT NULL DEFAULT 0,
            max_attempts         INTEGER CHECK(max_attempts IS NULL OR max_attempts >= 1),
            retry_backoff_secs   INTEGER CHECK(retry_backoff_secs IS NULL OR retry_backoff_secs >= 0),
            not_before           TEXT,
            created_at           TEXT NOT NULL,
            updated_at           TEXT NOT NULL,
            started_at           TEXT,
            completed_at         TEXT,
            last_output          TEXT,
            approval_grant_json  TEXT,
            failure_reported_at  TEXT,
            project_id           TEXT,
            assignee_session_key TEXT,
            manual_claim         INTEGER NOT NULL DEFAULT 0,
            evidence_json        TEXT,
            handoff_json         TEXT,
            UNIQUE (goal_id, key),
            UNIQUE (goal_id, position)
         );
         CREATE INDEX idx_xin_steps_goal ON xin_steps(goal_id, position);
         CREATE INDEX idx_xin_steps_ready ON xin_steps(status, not_before);
         CREATE INDEX idx_xin_steps_lease ON xin_steps(status, lease_expires_at);
         CREATE INDEX idx_xin_steps_owner ON xin_steps(lease_owner, status);
         CREATE INDEX idx_xin_steps_project ON xin_steps(project_id, manual_claim, status);

         CREATE TABLE xin_step_deps (
            goal_id    TEXT NOT NULL REFERENCES xin_goals(id) ON DELETE CASCADE,
            step_id    TEXT NOT NULL REFERENCES xin_steps(id) ON DELETE CASCADE,
            depends_on TEXT NOT NULL REFERENCES xin_steps(id) ON DELETE CASCADE,
            PRIMARY KEY (step_id, depends_on),
            CHECK (step_id <> depends_on)
         );
         CREATE INDEX idx_xin_step_deps_dependents ON xin_step_deps(depends_on);

         CREATE TABLE xin_step_runs (
            id             INTEGER PRIMARY KEY AUTOINCREMENT,
            step_id        TEXT NOT NULL REFERENCES xin_steps(id) ON DELETE CASCADE,
            goal_id        TEXT NOT NULL REFERENCES xin_goals(id) ON DELETE CASCADE,
            lease_epoch    INTEGER NOT NULL,
            run_id         TEXT NOT NULL,
            session_key    TEXT NOT NULL,
            provider       TEXT,
            model          TEXT,
            started_at     TEXT NOT NULL,
            finished_at    TEXT,
            status         TEXT NOT NULL DEFAULT 'running'
                CHECK(status IN ('running', 'completed', 'failed', 'lost', 'cancelled')),
            duration_ms    INTEGER,
            output_excerpt TEXT,
            UNIQUE (step_id, lease_epoch)
         );
         CREATE INDEX idx_xin_step_runs_goal ON xin_step_runs(goal_id, id);

         CREATE TABLE xin_workers (
            worker_id    TEXT PRIMARY KEY,
            kind         TEXT NOT NULL CHECK(kind IN ('daemon', 'chat')),
            started_at   TEXT NOT NULL,
            heartbeat_at TEXT NOT NULL
         );";

/// Path of the Xin store of `config`'s workspace (`{workspace}/xin/tasks.db`).
pub(crate) fn xin_db_path(config: &Config) -> PathBuf {
    config.workspace_dir.join("xin").join("tasks.db")
}

/// Open the store, run `f`, then drain the event outbox. When `f` succeeded
/// and changed any row, the store's waiter is woken ([`crate::xin::wake`]);
/// a call that wrote nothing, or whose only writes were the drain's, wakes
/// nobody.
pub(super) fn with_connection<T>(config: &Config, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let db_path = xin_db_path(config);
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create xin directory: {}", parent.display()))?;
    }

    let mut conn =
        Connection::open(&db_path).with_context(|| format!("Failed to open xin DB: {}", db_path.display()))?;

    // Concurrent task execution must queue behind the database lock, never be
    // turned into an error by it: the busy *handler* retries for as long as the
    // lock is held (warning periodically) where a `busy_timeout` would surface
    // `SQLITE_BUSY` the moment it expired.
    crate::runtime::sqlite_pool::install_busy_handler(&mut conn)?;

    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA secure_delete=ON;")
        .context("Failed to set xin DB pragmas")?;
    enable_wal(&conn, &db_path)?;
    ensure_schema(&conn, &db_path)?;

    let result = f(&conn);
    // Counted before the drain: `total_changes()` covers every row this
    // connection changed since it was opened, and the drain's own bookkeeping
    // (`delivered_at`, `attempt_count`) creates no Xin work. Counting it made a
    // failing delivery wake the dispatcher, whose next pass drained and failed
    // again: a busy loop for as long as the memory store refused the rows.
    let changes = result
        .is_ok()
        .then(|| conn.query_row("SELECT total_changes()", [], |row| row.get::<_, i64>(0)));
    if let Err(error) = deliver_pending_xin_event_outbox(&conn, &config.workspace_dir) {
        tracing::warn!("failed to drain Xin event outbox: {error}");
    }
    match changes {
        Some(Ok(changes)) if changes > 0 => crate::xin::wake::notify(&db_path),
        Some(Ok(_)) | None => {}
        Some(Err(error)) => {
            tracing::warn!(
                error = %crate::agent::diagnostics::error_class(&error),
                "xin store change count unavailable; waking the dispatcher"
            );
            crate::xin::wake::notify(&db_path);
        }
    }
    result
}

pub(super) fn with_immediate_connection<T>(config: &Config, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    with_connection(config, |conn| {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        match f(conn) {
            Ok(value) => {
                conn.execute_batch("COMMIT")?;
                Ok(value)
            }
            Err(error) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    })
}

pub(super) fn authoritative_now(conn: &Connection) -> Result<DateTime<Utc>> {
    let raw: String = conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| row.get(0))?;
    Ok(DateTime::parse_from_rfc3339(&raw)?.with_timezone(&Utc))
}
