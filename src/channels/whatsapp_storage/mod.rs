//! Pooled SQLite persistence layer for the native WhatsApp Web (`wa-rs`) client.
//!
//! `wa-rs` defines four asynchronous storage contracts (`SignalStore`, `AppSyncStore`,
//! `ProtocolStore`, and `DeviceStore`), whereas `rusqlite` performs blocking file I/O.
//! To keep Tokio worker threads responsive under heavy multi-session traffic, every
//! SQL operation is dispatched onto [`crate::runtime::blocking`] against an asymmetric
//! WAL [`SqliteConnectionPool`] (concurrent read-only snapshots paired with a single
//! serialized writer connection).

mod app_state;
mod schema;
mod signal_store;
#[cfg(test)]
mod tests;

pub use crate::runtime::sqlite_pool::SqlitePoolStats as WhatsAppStoragePoolStats;

use crate::runtime::sqlite_pool::{SqliteConnectionPool, default_read_pool_size};
use rusqlite::Connection;
use std::path::Path;
use std::sync::Arc;
use wa_rs_core::store::error::{Result as StoreResult, StoreError};

/// Default logical device slot persisted per SQLite database file.
const PRIMARY_DEVICE_SLOT: i32 = 1;

/// Per-connection SQLite durability tuning layered on top of the shared pool's
/// `journal_mode = WAL` and reader `query_only` pragmas.
const WAL_DURABILITY_PRAGMA: &str = "PRAGMA synchronous = NORMAL;";

/// Pooled `rusqlite` implementation of all `wa_rs_core` persistence traits.
#[derive(Clone)]
pub struct RusqliteStore {
    database_file: Arc<str>,
    pool: Arc<SqliteConnectionPool>,
    slot_id: i32,
}

impl std::fmt::Debug for RusqliteStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RusqliteStore")
            .field("database_file", &self.database_file)
            .field("slot_id", &self.slot_id)
            .field("pool_stats", &self.pool.stats())
            .finish()
    }
}

impl RusqliteStore {
    /// Open or create a WhatsApp Web session store using CPU-derived reader concurrency.
    pub fn new<P: AsRef<Path>>(db_path: P) -> anyhow::Result<Self> {
        Self::with_read_pool_size(db_path, None)
    }

    /// Open or create a WhatsApp Web session store with an optional reader-pool cap.
    pub fn with_read_pool_size<P: AsRef<Path>>(db_path: P, read_pool_size: Option<usize>) -> anyhow::Result<Self> {
        let path_ref = db_path.as_ref();
        if let Some(parent_dir) = path_ref.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent_dir)?;
        }

        let path_string = path_ref.to_string_lossy().into_owned();
        let reader_cap = read_pool_size.unwrap_or_else(default_read_pool_size);
        let pool = SqliteConnectionPool::builder(Path::new(&path_string))
            .max_readers(reader_cap)
            .writer_pragmas(WAL_DURABILITY_PRAGMA)
            .reader_pragmas(WAL_DURABILITY_PRAGMA)
            .build()?;

        let shared_pool = Arc::new(pool);
        SqliteConnectionPool::publish_metrics(&shared_pool);

        {
            let writer = shared_pool.write();
            schema::bootstrap_tables(&writer)?;
        }

        Ok(Self {
            database_file: Arc::from(path_string.as_str()),
            pool: shared_pool,
            slot_id: PRIMARY_DEVICE_SLOT,
        })
    }

    /// Snapshot current reader/writer occupancy and wait counters for health diagnostics.
    #[must_use]
    pub fn pool_stats(&self) -> WhatsAppStoragePoolStats {
        self.pool.stats()
    }

    pub(super) const fn device_slot(&self) -> i32 {
        self.slot_id
    }

    pub(super) fn db_path_arc(&self) -> Arc<str> {
        Arc::clone(&self.database_file)
    }

    /// Execute a read-only closure on the blocking thread pool using a pooled WAL reader.
    pub(super) async fn read_query<T, F>(&self, query_fn: F) -> StoreResult<T>
    where
        F: FnOnce(&Connection) -> StoreResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let pool = Arc::clone(&self.pool);
        let task = crate::runtime::blocking::spawn_blocking(move || {
            let checkout = pool.read().map_err(db_err)?;
            let conn = checkout.connection().map_err(db_err)?;
            query_fn(conn)
        });
        await_blocking_task(task).await
    }

    /// Execute a mutating closure on the blocking thread pool using the serialized writer.
    pub(super) async fn write_query<T, F>(&self, mutate_fn: F) -> StoreResult<T>
    where
        F: FnOnce(&mut Connection) -> StoreResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let pool = Arc::clone(&self.pool);
        let task = crate::runtime::blocking::spawn_blocking(move || {
            let mut writer = pool.write();
            mutate_fn(&mut writer)
        });
        await_blocking_task(task).await
    }
}

async fn await_blocking_task<T>(task: tokio::task::JoinHandle<StoreResult<T>>) -> StoreResult<T> {
    task.await
        .map_err(|join_err| StoreError::Database(format!("blocking SQLite worker aborted: {join_err}")))?
}

pub(super) fn db_err(err: impl std::fmt::Display) -> StoreError {
    StoreError::Database(err.to_string())
}

pub(super) fn optional_row<T>(outcome: rusqlite::Result<T>) -> StoreResult<Option<T>> {
    match outcome {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(err) => Err(db_err(err)),
    }
}

pub(super) fn conversion_failure<E>(err: E) -> rusqlite::Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    rusqlite::Error::ToSqlConversionFailure(Box::new(err))
}

pub(super) fn current_epoch_secs() -> i64 {
    chrono::Utc::now().timestamp()
}
