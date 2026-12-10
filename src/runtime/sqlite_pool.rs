//! Shared SQLite connection pooling: many readers, one serialized writer.
//!
//! Two stores need the same thing — [`crate::memory::sqlite`] for the agent
//! brain and [`crate::channels::whatsapp_storage`] for WhatsApp session state.
//! Neither may depend on the other, and both are consumed from
//! [`crate::runtime::blocking`] worker threads, so the pool lives next to the
//! blocking pool: the two halves encode the same runtime policy, which is that
//! work is offloaded and queued, never capped and never failed for waiting.
//!
//! # Why the pool is asymmetric
//!
//! SQLite is not PostgreSQL, so this deliberately does *not* mirror
//! [`crate::memory::postgres`]'s symmetric pool:
//!
//! - SQLite allows exactly one writer per database. Handing writes to N peer
//!   connections would not raise write throughput, it would only make our own
//!   connections collide on the database file lock and return `SQLITE_BUSY`.
//!   So every write shares one connection serialized by a mutex.
//! - Readers *are* genuinely concurrent, but only under WAL journalling.
//!   Without WAL a reader and the writer lock each other out and a reader pool
//!   would be pointless, so the pool turns WAL on itself rather than trusting a
//!   caller to have done it.
//!
//! # Why nothing here has a deadline
//!
//! This runtime places no cap on how many sessions, tools or turns run at once,
//! so a busy database must slow callers down rather than turn work that is
//! merely waiting its turn into an error. That applies at all three levels:
//!
//! - **Reader checkout** parks on a condvar with no deadline.
//! - **Writer checkout** blocks on the mutex with no deadline.
//! - **SQLite's own database lock** uses a busy *handler* that retries forever
//!   ([`wait_for_database_lock`]), not `busy_timeout`. A `busy_timeout` is a
//!   timeout by another name: after it expires the caller gets `SQLITE_BUSY`
//!   for a lock that is merely held by someone else, usually another process.
//!
//! The one deliberate exception is [`install_bounded_busy_handler`], for a store
//! whose callers sit on a request path and whose failure branch is a real,
//! tested behaviour rather than an outage (the chat assignment mailbox: a write
//! that fails costs durability for that mutation and nothing else). There,
//! waiting forever is the worse answer, because it converts a foreign lock into
//! a blocked request thread.
//!
//! Unbounded waiting is only acceptable because it is observable: every wait is
//! measured into [`SqlitePoolStats`], and a database lock held by another
//! connection emits a periodic `warn!` for as long as it is held.

use std::cell::Cell;
#[cfg(test)]
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use parking_lot::{Condvar, Mutex, MutexGuard};
use rusqlite::Connection;

/// Upper bound applied to a caller-supplied database-open timeout.
///
/// Opening the file is storage I/O, not agent work, so it is the one place a
/// caller may ask for a deadline at all; the cap keeps a mistyped value from
/// turning into an effectively infinite startup hang.
const OPEN_TIMEOUT_CAP_SECS: u64 = 300;

/// Read connections granted per available CPU when the size is not configured.
///
/// Two per core rather than one: a read is a mix of syscall wait (page faults
/// on the database file) and CPU (row decoding), so a little oversubscription
/// keeps cores busy without turning the pool into a thread farm.
const READ_POOL_SIZE_PER_CPU: usize = 2;

/// Lower bound for the derived read-pool size.
///
/// A single-core container still runs many concurrent sessions, each performing
/// several lookups per inbound message, so the floor sits above the core count.
const MIN_READ_POOL_SIZE: usize = 4;

/// Upper bound for the derived read-pool size.
///
/// Each connection costs a file descriptor and a private page cache. Past this
/// point SQLite's shared-memory index, not connection count, is the limit.
const MAX_READ_POOL_SIZE: usize = 32;

/// Longest single sleep the busy handler performs between retries.
const BUSY_MAX_BACKOFF_MS: u64 = 50;

/// Retries between successive warnings while a database lock is held.
///
/// With the backoff below this puts the first warning roughly 0.8 s into a
/// contended wait and repeats it about every 2 s, which is what makes waiting
/// forever an observable state rather than a silent hang.
const BUSY_WARN_EVERY_ATTEMPTS: u64 = 40;

/// Read-pool size to use when no explicit size is configured.
///
/// `available_parallelism` is cgroup-aware on Linux, so the derived value
/// tracks the slice of hardware the process actually has rather than the host's
/// core count. Both SQLite stores derive their default this way; the *keys*
/// stay separate (`memory.sqlite_read_pool_size` and
/// `channels_config.whatsapp.read_pool_size`) so the two databases can be sized
/// independently.
#[must_use]
pub fn default_read_pool_size() -> usize {
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    cpus.saturating_mul(READ_POOL_SIZE_PER_CPU)
        .clamp(MIN_READ_POOL_SIZE, MAX_READ_POOL_SIZE)
}

/// SQLite busy handler that waits for a contended database lock instead of
/// failing with `SQLITE_BUSY`.
///
/// This fires whenever another connection holds the database lock. That may be
/// another pool or standalone connection in this process, or another process
/// (a second daemon, a CLI inspecting the database file). Pools do not
/// serialize against each other, so in-process contention reaches this handler
/// too. Returning `true` asks SQLite to retry: contention must slow a caller
/// down rather than turn its work into an error.
///
/// The sleep grows with the retry count and is capped so a long wait neither
/// spins a CPU nor becomes invisible — every [`BUSY_WARN_EVERY_ATTEMPTS`]
/// retries it logs, because an unbounded wait is only defensible while it can
/// be seen from the outside.
fn wait_for_database_lock(attempts: i32) -> bool {
    #[cfg(test)]
    notify_busy_wait_watch();
    let attempt = u64::try_from(attempts).unwrap_or(0);
    if attempt > 0 && attempt.is_multiple_of(BUSY_WARN_EVERY_ATTEMPTS) {
        tracing::warn!(
            attempts = attempt,
            "SQLite database is locked by another connection; waiting rather than failing"
        );
    }
    let backoff = attempt.saturating_add(1).min(BUSY_MAX_BACKOFF_MS);
    thread::sleep(Duration::from_millis(backoff));
    true
}

/// Begin a transaction that may write: `BEGIN IMMEDIATE`.
///
/// Store invariant: every SQLite transaction that may write begins
/// IMMEDIATE; only read-only transactions stay deferred. A deferred
/// transaction takes a read snapshot at its first read and upgrades at its
/// first write. On a WAL database, when another connection to the same file
/// committed in between, that upgrade fails at once with `SQLITE_BUSY`
/// without consulting the busy handler. Taking the write lock up front lets
/// the connection's busy handler wait instead.
///
/// The caller must not already be inside a transaction on `conn`; nested
/// atomic writes go through [`in_write_scope`].
pub fn begin_immediate(conn: &Connection) -> rusqlite::Result<rusqlite::Transaction<'_>> {
    rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
}

/// Run `write` atomically on `conn`, whether or not a transaction is open.
///
/// On an autocommit connection the scope is its own `BEGIN IMMEDIATE`
/// transaction (see [`begin_immediate`]); inside an open transaction it is a
/// savepoint, so a failure undoes only this scope's writes. One fixed
/// savepoint name is enough: SQLite keeps savepoints on a stack and releases
/// the innermost one of a given name, and these scopes nest strictly. A bare
/// `SAVEPOINT` on an autocommit connection would instead begin a deferred
/// transaction, which is what the invariant forbids.
pub fn in_write_scope<T>(conn: &Connection, write: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    if conn.is_autocommit() {
        let transaction = begin_immediate(conn)?;
        let value = write()?;
        transaction.commit()?;
        return Ok(value);
    }
    conn.execute_batch("SAVEPOINT prx_write_scope")?;
    match write() {
        Ok(value) => {
            conn.execute_batch("RELEASE SAVEPOINT prx_write_scope")?;
            Ok(value)
        }
        Err(error) => {
            if let Err(rollback) =
                conn.execute_batch("ROLLBACK TO SAVEPOINT prx_write_scope; RELEASE SAVEPOINT prx_write_scope;")
            {
                tracing::warn!(
                    error = %crate::agent::diagnostics::error_class(&rollback),
                    "SQLite write scope savepoint rollback failed"
                );
            }
            Err(error)
        }
    }
}

/// Make `conn` wait for a contended database lock instead of returning
/// `SQLITE_BUSY`.
///
/// Pooled connections get this automatically; it is exported for the few
/// standalone connections that are opened outside a pool but share a database
/// file with one, so the whole process agrees on what a held lock means.
pub fn install_busy_handler(conn: &mut Connection) -> rusqlite::Result<()> {
    conn.busy_handler(Some(wait_for_database_lock))
}

/// How long the bounded busy handler waits before it gives the caller
/// `SQLITE_BUSY` instead of another retry.
///
/// Long enough to ride out any contention this process can create on its own,
/// short enough that a caller on a request path (a chat pull, for instance)
/// fails visibly rather than holding a connection for as long as a foreign
/// writer cares to keep the lock.
const BOUNDED_BUSY_WAIT_MS: u64 = 5_000;

/// [`BOUNDED_BUSY_WAIT_MS`] as a [`Duration`], for callers that budget a whole
/// request against it rather than a single statement.
pub const BOUNDED_BUSY_WAIT: Duration = Duration::from_millis(BOUNDED_BUSY_WAIT_MS);

thread_local! {
    /// Deadline shared by every bounded-busy statement this thread runs inside
    /// one [`BoundedBusyBudget`]. `None` means each statement is bounded on its
    /// own, which is the behaviour a caller that opened no budget gets.
    static BOUNDED_BUSY_DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// One contention budget for a whole transaction or request.
///
/// Without it the bound is *per statement*: a request that owes the database
/// four writes waits out [`BOUNDED_BUSY_WAIT`] four times while a foreign
/// process holds the file lock, so the caller's worst case grows with the
/// number of rows it touches rather than staying a property of the request.
/// Opening a budget pins one deadline for everything the thread does inside it,
/// so the first write spends the wait and the rest fail immediately.
///
/// Nesting is deliberate and safe: an inner budget observes the outer deadline
/// and restores it on drop, so a store method that opens one of its own does
/// not restart the clock its caller started.
pub struct BoundedBusyBudget {
    /// Deadline to put back on drop: `Some` when this guard nested inside
    /// another budget, `None` when it opened the outermost one.
    restore: Option<Instant>,
}

impl BoundedBusyBudget {
    /// Open (or join) a contention budget for the calling thread.
    #[must_use]
    pub fn start() -> Self {
        let restore = BOUNDED_BUSY_DEADLINE.with(Cell::get);
        if restore.is_none() {
            let deadline = Instant::now().checked_add(BOUNDED_BUSY_WAIT);
            BOUNDED_BUSY_DEADLINE.with(|cell| cell.set(deadline));
        }
        Self { restore }
    }
}

impl Drop for BoundedBusyBudget {
    fn drop(&mut self) {
        BOUNDED_BUSY_DEADLINE.with(|cell| cell.set(self.restore));
    }
}

/// How much of the calling thread's contention budget is left.
///
/// [`BOUNDED_BUSY_WAIT`] when no budget is open, so a caller that bounds a
/// lock acquisition with it behaves the same way a single statement would.
#[must_use]
pub fn bounded_busy_remaining() -> Duration {
    BOUNDED_BUSY_DEADLINE
        .with(Cell::get)
        .map_or(BOUNDED_BUSY_WAIT, |deadline| {
            deadline.saturating_duration_since(Instant::now())
        })
}

/// Total time [`wait_for_database_lock`] has already slept after `attempts`
/// retries, given its backoff schedule.
///
/// The handler is a bare `fn` pointer with no state of its own, so the elapsed
/// wait is reconstructed from the retry count rather than measured.
const fn cumulative_backoff_ms(attempts: u64) -> u64 {
    // Sleeps grow 1, 2, 3 … ms until they saturate at `BUSY_MAX_BACKOFF_MS`.
    let ramp = if attempts < BUSY_MAX_BACKOFF_MS {
        attempts
    } else {
        BUSY_MAX_BACKOFF_MS
    };
    let ramp_total = ramp * (ramp + 1) / 2;
    let capped = attempts.saturating_sub(ramp);
    ramp_total + capped * BUSY_MAX_BACKOFF_MS
}

/// Busy handler with a deadline: wait out contention, but not forever.
fn wait_for_database_lock_bounded(attempts: i32) -> bool {
    let attempt = u64::try_from(attempts).unwrap_or(0);
    // A budget, when one is open, is the whole request's clock; without one the
    // retry count is the only evidence this stateless handler has.
    let exhausted = BOUNDED_BUSY_DEADLINE.with(Cell::get).map_or_else(
        || cumulative_backoff_ms(attempt) >= BOUNDED_BUSY_WAIT_MS,
        |deadline| Instant::now() >= deadline,
    );
    if exhausted {
        tracing::error!(
            attempts = attempt,
            waited_ms = BOUNDED_BUSY_WAIT_MS,
            "SQLite database stayed locked by another connection past the bounded wait; failing this write"
        );
        return false;
    }
    wait_for_database_lock(attempts)
}

/// Make `conn` wait for a contended lock for at most [`BOUNDED_BUSY_WAIT_MS`]
/// and then return `SQLITE_BUSY`.
///
/// For stores whose callers are on a latency-sensitive path and whose failure
/// branch is a real, tested behaviour rather than an outage: a bounded wait
/// turns "another process holds the lock" into an error the caller already
/// knows how to survive, instead of a blocked thread.
pub fn install_bounded_busy_handler(conn: &mut Connection) -> rusqlite::Result<()> {
    conn.busy_handler(Some(wait_for_database_lock_bounded))
}

/// Point-in-time view of a [`SqliteConnectionPool`].
///
/// Exposed so a health endpoint can tell "slow because the database is busy"
/// apart from "slow because the model is thinking" without attaching a
/// debugger. The `reader_*` fields describe the pool; the `write_*` fields
/// describe the single serialized writer, which SQLite requires and which
/// therefore has no pool of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqlitePoolStats {
    /// Configured ceiling on live reader connections.
    pub max_readers: usize,
    /// Readers checked out, including in-flight open attempts.
    pub readers_in_use: usize,
    /// Established readers parked for reuse.
    pub readers_idle: usize,
    /// Read checkouts currently blocked waiting for a reader to come back.
    pub reader_waiters: usize,
    /// Total read checkouts served since startup.
    pub reader_acquisitions: u64,
    /// Read checkouts that had to wait because the pool was saturated.
    pub saturated_reader_acquisitions: u64,
    /// Cumulative time callers spent waiting for a reader.
    pub total_reader_wait: Duration,
    /// Reader connections opened since startup.
    pub reader_connects: u64,
    /// Reader connections torn down instead of recycled.
    pub reader_discards: u64,
    /// Total write checkouts served since startup.
    pub write_acquisitions: u64,
    /// Write checkouts that found the writer already busy.
    pub contended_write_acquisitions: u64,
    /// Callers currently queued for the writer.
    pub write_waiters: usize,
    /// Cumulative time callers spent waiting for the writer.
    pub total_write_wait: Duration,
}

/// Cumulative pool counters. All `Relaxed`: they are diagnostics, never used to
/// make a decision another thread depends on.
#[derive(Debug, Default)]
struct PoolMetrics {
    reader_acquisitions: AtomicU64,
    saturated_reader_acquisitions: AtomicU64,
    reader_wait_nanos: AtomicU64,
    reader_connects: AtomicU64,
    reader_discards: AtomicU64,
    write_acquisitions: AtomicU64,
    contended_write_acquisitions: AtomicU64,
    write_wait_nanos: AtomicU64,
    write_waiters: AtomicUsize,
}

impl PoolMetrics {
    /// Add an elapsed duration to a nanosecond counter without overflowing.
    fn add_wait(counter: &AtomicU64, waited: Duration) {
        let nanos = u64::try_from(waited.as_nanos()).unwrap_or(u64::MAX);
        counter.fetch_add(nanos, Ordering::Relaxed);
    }
}

/// Mutable reader-pool state guarded by a single lock.
struct ReaderPoolState {
    /// Established readers available for reuse.
    idle: Vec<Connection>,
    /// Readers handed to callers plus slots reserved for open attempts, tracked
    /// separately from `idle` so `leased + idle.len()` never exceeds
    /// `max_readers`.
    leased: usize,
    /// Callers currently parked on the condvar.
    waiters: usize,
}

impl crate::runtime::registry::PoolStatsSource for SqliteConnectionPool {
    fn pool_kind(&self) -> &'static str {
        "sqlite"
    }

    fn pool_name(&self) -> String {
        self.db_path.display().to_string()
    }

    fn pool_metrics(&self) -> serde_json::Value {
        let stats = self.stats();
        serde_json::json!({
            "max_readers": stats.max_readers,
            "readers_in_use": stats.readers_in_use,
            "readers_idle": stats.readers_idle,
            "reader_waiters": stats.reader_waiters,
            "reader_acquisitions": stats.reader_acquisitions,
            "saturated_reader_acquisitions": stats.saturated_reader_acquisitions,
            "total_reader_wait_ms": stats.total_reader_wait.as_millis(),
            "reader_connects": stats.reader_connects,
            "reader_discards": stats.reader_discards,
            "write_acquisitions": stats.write_acquisitions,
            "contended_write_acquisitions": stats.contended_write_acquisitions,
            "write_waiters": stats.write_waiters,
            "total_write_wait_ms": stats.total_write_wait.as_millis(),
        })
    }
}

/// Builder for [`SqliteConnectionPool`].
///
/// Everything the two stores disagree about is a knob here rather than a branch
/// inside the pool: connection-scoped PRAGMAs, the open timeout, and whether
/// guards scrub leftover transactions on release. The two invariants that make
/// the pool sound — WAL on the writer, `query_only` on every reader — are not
/// negotiable and are applied by [`SqlitePoolBuilder::build`] itself.
pub struct SqlitePoolBuilder {
    db_path: Arc<Path>,
    max_readers: usize,
    open_timeout_secs: Option<u64>,
    writer_pragmas: &'static str,
    reader_pragmas: &'static str,
    reset_transactions_on_release: bool,
    reuse_statements: bool,
}

impl SqlitePoolBuilder {
    /// Ceiling on concurrently checked-out readers.
    ///
    /// This bounds connections, not work: a caller that finds every reader busy
    /// queues for one instead of failing. Zero is clamped to one, because a
    /// pool that can never hand anything out would deadlock every reader.
    #[must_use]
    pub const fn max_readers(mut self, max_readers: usize) -> Self {
        self.max_readers = if max_readers == 0 { 1 } else { max_readers };
        self
    }

    /// Cap on how long *opening the database file* may take.
    ///
    /// `None` (the default) waits indefinitely. This is storage I/O, not agent
    /// work — it never limits how long a query, a tool call or a turn may run.
    #[must_use]
    pub const fn open_timeout_secs(mut self, open_timeout_secs: Option<u64>) -> Self {
        self.open_timeout_secs = open_timeout_secs;
        self
    }

    /// Extra connection-scoped PRAGMAs for the writer, applied after WAL.
    #[must_use]
    pub const fn writer_pragmas(mut self, pragmas: &'static str) -> Self {
        self.writer_pragmas = pragmas;
        self
    }

    /// Extra connection-scoped PRAGMAs for every reader.
    ///
    /// PRAGMAs are per-connection state, so a pooled reader is useless unless
    /// it is configured like the writer; whatever tuning the writer got must be
    /// repeated here. `query_only` is added by the pool afterwards and cannot
    /// be opted out of.
    #[must_use]
    pub const fn reader_pragmas(mut self, pragmas: &'static str) -> Self {
        self.reader_pragmas = pragmas;
        self
    }

    /// Roll back a transaction left open on a connection when its guard drops.
    ///
    /// `rusqlite::Transaction` already rolls itself back, so this only matters
    /// for stores that issue a bare `BEGIN` through `execute`/`execute_batch`:
    /// on the writer such a transaction would stall every later write, and on a
    /// reader it would pin an old WAL snapshot for every later user of that
    /// connection. Off by default, since the check costs a call on every
    /// release and only pays for itself where bare `BEGIN` is reachable.
    #[must_use]
    pub const fn reset_transactions_on_release(mut self, reset: bool) -> Self {
        self.reset_transactions_on_release = reset;
        self
    }

    /// Let statements kept in each connection's statement cache be reused.
    ///
    /// SQLite marks a statement for re-preparation whenever a parameter that
    /// its plan looked at (a `LIMIT ?`, a parameter compared against a small
    /// integer in a join or ordered query, a partial-index term) is rebound,
    /// and the statement cache clears the bindings of every statement it takes
    /// back, so without this every cached statement is compiled again on its
    /// next use. This turns on SQLite's query planner stability guarantee
    /// (plans no longer depend on the values bound) and sizes the cache to
    /// [`STATEMENT_CACHE_CAPACITY`], on the writer and on every reader at
    /// open. Results do not change; only how often a statement is compiled.
    #[must_use]
    pub const fn reuse_statements(mut self, reuse: bool) -> Self {
        self.reuse_statements = reuse;
        self
    }

    /// Open the writer connection and return a pool with an empty reader set.
    ///
    /// Readers are opened lazily, so a workload that never reads concurrently
    /// never pays for connections it does not use.
    pub fn build(self) -> anyhow::Result<SqliteConnectionPool> {
        let writer = open_connection(&self.db_path, self.open_timeout_secs, self.reuse_statements)?;

        // WAL is a prerequisite for the reader pool, not a tuning knob: without
        // it readers and the writer lock each other out and pooling readers
        // would only add `SQLITE_BUSY`. It is set on the writer because the
        // journal mode is a property of the database file, not of a connection.
        // Check first so an already-WAL database under concurrent opens avoids
        // an exclusive lock upgrade race (`SQLITE_BUSY`) in parallel tests.
        let current_mode: String = writer
            .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
            .unwrap_or_default();
        if !current_mode.eq_ignore_ascii_case("wal") {
            let mut last_err = None;
            for attempt in 0..8 {
                let applied: Result<String, _> = writer.query_row("PRAGMA journal_mode = WAL;", [], |row| row.get(0));
                match applied {
                    Ok(mode) if mode.eq_ignore_ascii_case("wal") => {
                        last_err = None;
                        break;
                    }
                    Ok(other) => {
                        last_err = Some(anyhow::anyhow!("journal_mode remained '{other}'"));
                    }
                    Err(err) => {
                        last_err = Some(anyhow::Error::from(err));
                    }
                }
                std::thread::sleep(Duration::from_millis(15 * (attempt + 1)));
            }
            if let Some(err) = last_err {
                return Err(err.context("SQLite failed to enable WAL journalling"));
            }
        }
        if !self.writer_pragmas.is_empty() {
            writer
                .execute_batch(self.writer_pragmas)
                .context("SQLite failed to configure writer connection")?;
        }

        Ok(SqliteConnectionPool {
            writer: Mutex::new(writer),
            readers: Mutex::new(ReaderPoolState {
                idle: Vec::new(),
                leased: 0,
                waiters: 0,
            }),
            reader_available: Condvar::new(),
            db_path: self.db_path,
            open_timeout_secs: self.open_timeout_secs,
            reader_pragmas: self.reader_pragmas,
            max_readers: self.max_readers,
            reset_transactions_on_release: self.reset_transactions_on_release,
            reuse_statements: self.reuse_statements,
            metrics: PoolMetrics::default(),
        })
    }
}

/// SQLite connection management for one database file: many readers, one
/// writer. See the module documentation for why it is shaped this way.
pub struct SqliteConnectionPool {
    /// The single writer. Every mutating statement and every transaction runs
    /// here, which is what keeps SQLite's one-writer rule from turning into
    /// `SQLITE_BUSY` storms between our own connections.
    writer: Mutex<Connection>,
    /// Read connections, grown lazily up to `max_readers`.
    readers: Mutex<ReaderPoolState>,
    /// Signalled whenever a reader is returned or a reserved slot is freed.
    reader_available: Condvar,
    db_path: Arc<Path>,
    open_timeout_secs: Option<u64>,
    reader_pragmas: &'static str,
    max_readers: usize,
    reset_transactions_on_release: bool,
    /// Whether every connection is opened for statement reuse
    /// ([`SqlitePoolBuilder::reuse_statements`]).
    reuse_statements: bool,
    metrics: PoolMetrics,
}

impl SqliteConnectionPool {
    /// Start configuring a pool for `db_path`.
    #[must_use]
    pub fn builder(db_path: impl Into<PathBuf>) -> SqlitePoolBuilder {
        SqlitePoolBuilder {
            db_path: Arc::from(db_path.into()),
            max_readers: default_read_pool_size(),
            open_timeout_secs: None,
            writer_pragmas: "",
            reader_pragmas: "",
            reset_transactions_on_release: false,
            reuse_statements: false,
        }
    }

    /// Check out a reader, waiting indefinitely while the pool is saturated.
    pub fn read(&self) -> anyhow::Result<SqliteReadGuard<'_>> {
        let started = Instant::now();
        let mut queued = false;

        let mut readers = self.readers.lock();
        let recycled = loop {
            if let Some(conn) = readers.idle.pop() {
                readers.leased = readers.leased.saturating_add(1);
                break Some(conn);
            }
            if readers.leased < self.max_readers {
                // Reserve the slot before dropping the lock so concurrent
                // openers can never overshoot `max_readers`; opening a
                // connection touches the filesystem and must not hold the lock.
                readers.leased = readers.leased.saturating_add(1);
                break None;
            }
            queued = true;
            readers.waiters = readers.waiters.saturating_add(1);
            self.reader_available.wait(&mut readers);
            readers.waiters = readers.waiters.saturating_sub(1);
        };
        drop(readers);

        let conn = match recycled {
            Some(conn) => conn,
            None => self.open_reserved_reader()?,
        };
        self.record_read_acquisition(started, queued);
        Ok(SqliteReadGuard {
            pool: self,
            conn: Some(conn),
        })
    }

    /// Check out the writer, waiting indefinitely while another writer runs.
    ///
    /// Infallible by construction: the writer connection is opened once during
    /// startup, so acquiring it can only ever mean waiting for the mutex.
    #[track_caller]
    pub fn write(&self) -> SqliteWriteGuard<'_> {
        if let Some(guard) = self.writer.try_lock() {
            self.metrics.write_acquisitions.fetch_add(1, Ordering::Relaxed);
            return self.hold_writer(guard);
        }

        // Another write is in flight. Wait it out without a deadline: SQLite
        // has exactly one writer, so queueing here is precisely what stops our
        // own connections from fighting over the database write lock, and work
        // that is merely waiting its turn must never be failed for waiting.
        let started = Instant::now();
        self.metrics.write_waiters.fetch_add(1, Ordering::Relaxed);
        let guard = self.writer.lock();
        self.metrics.write_waiters.fetch_sub(1, Ordering::Relaxed);

        let waited = started.elapsed();
        self.metrics.write_acquisitions.fetch_add(1, Ordering::Relaxed);
        self.metrics
            .contended_write_acquisitions
            .fetch_add(1, Ordering::Relaxed);
        PoolMetrics::add_wait(&self.metrics.write_wait_nanos, waited);
        tracing::debug!(
            waited_ms = waited.as_millis(),
            "SQLite writer busy; caller queued instead of failing"
        );
        self.hold_writer(guard)
    }

    /// Acquire the writer within a caller-owned deadline. Ordinary writers
    /// retain the unbounded `write` contract.
    #[track_caller]
    pub fn write_until(&self, deadline: Instant) -> anyhow::Result<SqliteWriteGuard<'_>> {
        anyhow::ensure!(
            crate::runtime::logical_clock::deadline_now(deadline) < deadline,
            "SQLite writer deadline elapsed"
        );
        let started = Instant::now();
        let guard = if let Some(guard) = self.writer.try_lock() {
            guard
        } else {
            self.metrics.write_waiters.fetch_add(1, Ordering::Relaxed);
            #[cfg(test)]
            let guard = if crate::runtime::logical_clock::is_logical_deadline(deadline) {
                loop {
                    if crate::runtime::logical_clock::deadline_now(deadline) >= deadline {
                        break None;
                    }
                    if let Some(guard) = self.writer.try_lock_for(std::time::Duration::from_millis(5)) {
                        break Some(guard);
                    }
                }
            } else {
                self.writer.try_lock_until(deadline)
            };
            #[cfg(not(test))]
            let guard = self.writer.try_lock_until(deadline);
            self.metrics.write_waiters.fetch_sub(1, Ordering::Relaxed);
            self.metrics
                .contended_write_acquisitions
                .fetch_add(1, Ordering::Relaxed);
            PoolMetrics::add_wait(&self.metrics.write_wait_nanos, started.elapsed());
            guard.ok_or_else(|| anyhow::anyhow!("SQLite writer deadline elapsed"))?
        };
        anyhow::ensure!(
            crate::runtime::logical_clock::deadline_now(deadline) < deadline,
            "SQLite writer deadline elapsed"
        );
        self.metrics.write_acquisitions.fetch_add(1, Ordering::Relaxed);
        Ok(self.hold_writer(guard))
    }

    #[track_caller]
    fn hold_writer<'a>(&'a self, guard: MutexGuard<'a, Connection>) -> SqliteWriteGuard<'a> {
        #[cfg(test)]
        WRITE_DB_PATH.with(|cell| {
            *cell.borrow_mut() = Some(Arc::clone(&self.db_path));
        });
        SqliteWriteGuard {
            pool: self,
            guard,
            acquired: Instant::now(),
            site: std::panic::Location::caller(),
        }
    }

    /// Snapshot the pool counters.
    ///
    /// Nothing here throttles: the numbers exist so saturation is observable
    /// rather than enforced.
    #[must_use]
    pub fn stats(&self) -> SqlitePoolStats {
        let readers = self.readers.lock();
        let readers_in_use = readers.leased;
        let readers_idle = readers.idle.len();
        let reader_waiters = readers.waiters;
        drop(readers);

        SqlitePoolStats {
            max_readers: self.max_readers,
            readers_in_use,
            readers_idle,
            reader_waiters,
            reader_acquisitions: self.metrics.reader_acquisitions.load(Ordering::Relaxed),
            saturated_reader_acquisitions: self.metrics.saturated_reader_acquisitions.load(Ordering::Relaxed),
            total_reader_wait: Duration::from_nanos(self.metrics.reader_wait_nanos.load(Ordering::Relaxed)),
            reader_connects: self.metrics.reader_connects.load(Ordering::Relaxed),
            reader_discards: self.metrics.reader_discards.load(Ordering::Relaxed),
            write_acquisitions: self.metrics.write_acquisitions.load(Ordering::Relaxed),
            contended_write_acquisitions: self.metrics.contended_write_acquisitions.load(Ordering::Relaxed),
            write_waiters: self.metrics.write_waiters.load(Ordering::Relaxed),
            total_write_wait: Duration::from_nanos(self.metrics.write_wait_nanos.load(Ordering::Relaxed)),
        }
    }

    /// Publish this pool's counters to the runtime pool report.
    ///
    /// Called once per pool, right after it is placed in an `Arc`: the registry
    /// keeps only a `Weak`, so a pool that is dropped disappears from the report
    /// without any deregistration step.
    pub fn publish_metrics(pool: &Arc<Self>) {
        let concrete = Arc::clone(pool);
        let source: Arc<dyn crate::runtime::registry::PoolStatsSource> = concrete;
        crate::runtime::registry::register_pool(&source);
    }

    /// Open one reader connection.
    ///
    /// Opened read/write but pinned to `query_only`: the flag rejects writes at
    /// the SQLite layer just as `SQLITE_OPEN_READ_ONLY` would, while still
    /// letting the connection create the WAL shared-memory index, which a
    /// read-only handle cannot always do. It is the safety net for the
    /// read/write split at the call sites: a statement misrouted to a reader
    /// fails loudly instead of silently competing for SQLite's write lock.
    fn open_reader(&self) -> anyhow::Result<Connection> {
        let conn = open_connection(&self.db_path, self.open_timeout_secs, self.reuse_statements)?;
        if !self.reader_pragmas.is_empty() {
            conn.execute_batch(self.reader_pragmas)
                .context("SQLite failed to configure reader connection")?;
        }
        conn.execute_batch("PRAGMA query_only = ON;")
            .context("SQLite failed to pin reader connection to read-only")?;
        Ok(conn)
    }

    /// Open a reader for an already-reserved slot, releasing the slot again if
    /// the open fails — otherwise a transient failure would permanently shrink
    /// the pool.
    fn open_reserved_reader(&self) -> anyhow::Result<Connection> {
        match self.open_reader() {
            Ok(conn) => {
                self.metrics.reader_connects.fetch_add(1, Ordering::Relaxed);
                Ok(conn)
            }
            Err(error) => {
                self.release_reader(None);
                Err(error)
            }
        }
    }

    fn record_read_acquisition(&self, started: Instant, queued: bool) {
        let waited = started.elapsed();
        self.metrics.reader_acquisitions.fetch_add(1, Ordering::Relaxed);
        PoolMetrics::add_wait(&self.metrics.reader_wait_nanos, waited);
        if queued {
            self.metrics
                .saturated_reader_acquisitions
                .fetch_add(1, Ordering::Relaxed);
            tracing::debug!(
                waited_ms = waited.as_millis(),
                max_readers = self.max_readers,
                "SQLite reader pool saturated; caller queued instead of failing"
            );
        }
    }

    /// Return a reader, or release a reserved slot when `conn` is `None`.
    fn release_reader(&self, conn: Option<Connection>) {
        {
            let mut readers = self.readers.lock();
            readers.leased = readers.leased.saturating_sub(1);
            if let Some(conn) = conn {
                readers.idle.push(conn);
            }
        }
        self.reader_available.notify_one();
    }
}

/// Statements each connection of a pool opened for statement reuse keeps
/// prepared: room for every distinct statement of a mailbox delivery round.
pub const STATEMENT_CACHE_CAPACITY: usize = 128;

/// Open one connection and give it this runtime's lock-waiting policy, and,
/// when `reuse_statements` is set, a stable query planner and a statement
/// cache of [`STATEMENT_CACHE_CAPACITY`] (see
/// [`SqlitePoolBuilder::reuse_statements`]).
fn open_connection(
    db_path: &Path,
    open_timeout_secs: Option<u64>,
    reuse_statements: bool,
) -> anyhow::Result<Connection> {
    let mut conn = match open_timeout_secs {
        Some(secs) => open_with_deadline(db_path, secs)?,
        None => Connection::open(db_path).context("SQLite failed to open database")?,
    };
    install_busy_handler(&mut conn).context("SQLite failed to install busy handler")?;
    if reuse_statements {
        conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG, true)
            .context("SQLite failed to enable the query planner stability guarantee")?;
        conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE_CAPACITY);
    }
    Ok(conn)
}

/// Open a connection, giving up if the file cannot be opened within `secs`.
///
/// `Connection::open` has no cancellation of its own, so the open runs on a
/// throwaway thread and the caller waits on a channel; a stuck open leaks that
/// one thread rather than wedging the caller forever.
fn open_with_deadline(db_path: &Path, secs: u64) -> anyhow::Result<Connection> {
    let capped = secs.min(OPEN_TIMEOUT_CAP_SECS);
    let owned = db_path.to_path_buf();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = Connection::open(&owned);
        let _ = tx.send(result);
    });
    match rx.recv_timeout(Duration::from_secs(capped)) {
        Ok(Ok(conn)) => Ok(conn),
        Ok(Err(error)) => Err(error).context("SQLite failed to open database"),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            anyhow::bail!("SQLite connection open timed out after {capped} seconds")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            anyhow::bail!("SQLite open thread exited unexpectedly")
        }
    }
}

/// A reader checked out of a [`SqliteConnectionPool`].
///
/// Returning it happens in `Drop`, so a caller that fails or unwinds mid-query
/// can never leak a slot. The connection is held in an `Option` only so `Drop`
/// can move it back into the pool; use [`SqliteReadGuard::connection`] to reach
/// it. `Deref` is deliberately not implemented: it could not report the empty
/// case without an `unwrap`, which this codebase forbids.
pub struct SqliteReadGuard<'pool> {
    pool: &'pool SqliteConnectionPool,
    conn: Option<Connection>,
}

impl SqliteReadGuard<'_> {
    /// Borrow the checked-out reader.
    pub fn connection(&self) -> anyhow::Result<&Connection> {
        self.conn.as_ref().context("pooled SQLite reader is unavailable")
    }
}

impl Drop for SqliteReadGuard<'_> {
    fn drop(&mut self) {
        let conn = self.conn.take();
        let recycled = match conn {
            Some(conn) if !self.pool.reset_transactions_on_release || conn.is_autocommit() => Some(conn),
            // A reader that still has a transaction open would pin an old WAL
            // snapshot for every later user of this connection, so roll it back
            // before recycling and drop the connection if even that fails.
            Some(conn) => match conn.execute_batch("ROLLBACK") {
                Ok(()) => Some(conn),
                Err(error) => {
                    tracing::warn!(%error, "discarding SQLite reader with an unfinished transaction");
                    self.pool.metrics.reader_discards.fetch_add(1, Ordering::Relaxed);
                    None
                }
            },
            None => None,
        };
        self.pool.release_reader(recycled);
    }
}

/// A writer held longer than this is reported once when it is released.
const WRITER_HOLD_WARN: Duration = Duration::from_millis(250);

/// Exclusive access to a pool's single writer.
///
/// Derefs to the connection, and to `&mut Connection` so multi-statement work
/// can open a transaction — which is the only way to make it atomic.
pub struct SqliteWriteGuard<'pool> {
    pool: &'pool SqliteConnectionPool,
    guard: MutexGuard<'pool, Connection>,
    /// When the writer was handed out, for the long-hold observation.
    acquired: Instant,
    /// The call site that took the writer, reported only by the long-hold warning.
    site: &'static std::panic::Location<'static>,
}

impl std::ops::Deref for SqliteWriteGuard<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.guard
    }
}

impl std::ops::DerefMut for SqliteWriteGuard<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.guard
    }
}

impl Drop for SqliteWriteGuard<'_> {
    fn drop(&mut self) {
        // `rusqlite::Transaction` rolls itself back on drop, but a raw `BEGIN`
        // issued through `execute` would otherwise stay open on the shared
        // writer and stall every later write.
        if self.pool.reset_transactions_on_release && !self.guard.is_autocommit() {
            if let Err(error) = self.guard.execute_batch("ROLLBACK") {
                tracing::warn!(%error, "failed to roll back leftover SQLite write transaction");
            }
        }
        let held = self.acquired.elapsed();
        if held > WRITER_HOLD_WARN {
            // Observation only: duration and code location, never SQL or ids.
            tracing::warn!(
                held_ms = held.as_millis(),
                site = %format_args!("{}:{}", self.site.file(), self.site.line()),
                "SQLite writer held long"
            );
        }
        #[cfg(test)]
        WRITE_DB_PATH.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

#[cfg(test)]
thread_local! {
    static WRITE_DB_PATH: RefCell<Option<Arc<Path>>> = const { RefCell::new(None) };
}

#[cfg(test)]
struct BusyWaitWatch {
    db_path: PathBuf,
    waiting: mpsc::SyncSender<()>,
}

#[cfg(test)]
static BUSY_WAIT_WATCH: Mutex<Option<BusyWaitWatch>> = Mutex::new(None);

#[cfg(test)]
fn db_paths_match(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

#[cfg(test)]
fn notify_busy_wait_watch() {
    let path = WRITE_DB_PATH.with(|cell| cell.borrow().clone());
    let Some(path) = path else {
        return;
    };
    let watch = BUSY_WAIT_WATCH.lock();
    let Some(watch) = watch.as_ref() else {
        return;
    };
    if db_paths_match(&path, &watch.db_path) {
        let _ = watch.waiting.try_send(());
    }
}

/// Observe the next SQLite busy-handler wait on `db_path` (BEGIN IMMEDIATE
/// blocked by another pool's write lock). Unrelated databases leave the watch
/// in place.
#[cfg(test)]
#[must_use]
pub(crate) fn arm_busy_wait_watch(db_path: PathBuf) -> (mpsc::Receiver<()>, BusyWaitWatchGuard) {
    let (waiting, rx) = mpsc::sync_channel(1);
    *BUSY_WAIT_WATCH.lock() = Some(BusyWaitWatch { db_path, waiting });
    (rx, BusyWaitWatchGuard)
}

#[cfg(test)]
pub(crate) struct BusyWaitWatchGuard;

#[cfg(test)]
impl Drop for BusyWaitWatchGuard {
    fn drop(&mut self) {
        *BUSY_WAIT_WATCH.lock() = None;
    }
}

/// Test-only `tracing` capture, shared by every store that must prove an
/// unbounded wait stayed observable.
///
/// The busy handler's promise is "wait forever, but say so": a test that asserts
/// only the wait would let the warning rot away silently, so the assertion needs
/// the log text. It lives here rather than in each store's test module because
/// the policy it verifies is defined here.
#[cfg(test)]
pub(crate) mod log_capture {
    use std::io::Write;
    use std::sync::Arc;

    use parking_lot::Mutex;
    use tracing_subscriber::fmt::writer::MakeWriter;

    /// Collects formatted `tracing` output so a test can assert that a log line
    /// was actually emitted rather than assuming it was.
    #[derive(Clone, Default)]
    pub(crate) struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

    impl CapturedLogs {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock()).into_owned()
        }
    }

    impl Write for CapturedLogs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for CapturedLogs {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// Run `f` with every `tracing` event on this thread captured.
    pub(crate) fn capturing_logs<T>(f: impl FnOnce() -> T) -> (T, String) {
        let logs = CapturedLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .finish();
        let value = tracing::subscriber::with_default(subscriber, f);
        let text = logs.text();
        (value, text)
    }
}

#[cfg(test)]
mod tests {
    use super::log_capture::capturing_logs;
    use super::*;

    fn temp_pool(dir: &tempfile::TempDir, max_readers: usize) -> SqliteConnectionPool {
        let pool = SqliteConnectionPool::builder(dir.path().join("pool-test.db"))
            .max_readers(max_readers)
            .reset_transactions_on_release(true)
            .build()
            .expect("test: build pool");
        pool.write()
            .execute_batch("CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY);")
            .expect("test: create table");
        pool
    }

    #[test]
    fn derived_read_pool_size_respects_bounds() {
        let derived = default_read_pool_size();
        assert!(derived >= MIN_READ_POOL_SIZE);
        assert!(derived <= MAX_READ_POOL_SIZE);
    }

    #[test]
    fn busy_handler_warns_periodically_and_never_gives_up() {
        // Attempt 1 is far too early to be worth a log line.
        let (retry, quiet) = capturing_logs(|| wait_for_database_lock(1));
        assert!(retry, "the handler must always ask SQLite to retry");
        assert!(
            !quiet.contains("locked by another connection"),
            "an early retry must not warn: {quiet}"
        );

        // The periodic warning is what makes an unbounded wait observable.
        let attempt = i32::try_from(BUSY_WARN_EVERY_ATTEMPTS).unwrap_or(i32::MAX);
        let (retry, warned) = capturing_logs(|| wait_for_database_lock(attempt));
        assert!(retry, "the handler must always ask SQLite to retry");
        assert!(
            warned.contains("WARN") && warned.contains("locked by another connection"),
            "every {BUSY_WARN_EVERY_ATTEMPTS} retries must warn, got: {warned}"
        );
    }

    #[test]
    fn pooled_connections_carry_no_busy_deadline() {
        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let pool = temp_pool(&dir, 2);

        // Installing a busy handler clears SQLite's `busy_timeout`, so a zero
        // here is the direct evidence that no deadline survives on either kind
        // of connection: a contended lock waits instead of failing.
        let writer_timeout: i64 = pool
            .write()
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .expect("test: writer busy_timeout");
        assert_eq!(writer_timeout, 0, "the writer must not carry a lock deadline");

        let reader = pool.read().expect("test: reader checkout");
        let reader_timeout: i64 = reader
            .connection()
            .expect("test: reader connection")
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .expect("test: reader busy_timeout");
        assert_eq!(reader_timeout, 0, "readers must not carry a lock deadline either");
    }

    #[test]
    fn write_blocked_by_another_process_waits_and_warns_instead_of_failing() {
        /// How long the simulated other process keeps the database locked. Long
        /// enough for the periodic warning to fire at least once.
        const HELD_FOR: Duration = Duration::from_millis(1_400);

        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let pool = temp_pool(&dir, 2);
        let holder_path = dir.path().join("pool-test.db");

        // A second connection stands in for another process holding the
        // database write lock. It has no busy handler of its own, so it takes
        // the lock immediately.
        let (locked_tx, locked_rx) = mpsc::channel::<()>();
        let holder = thread::spawn(move || {
            let conn = Connection::open(&holder_path).expect("test: holder connection");
            conn.execute_batch("BEGIN IMMEDIATE; INSERT INTO items (id) VALUES (1);")
                .expect("test: hold the write lock");
            locked_tx.send(()).expect("test: report lock held");
            thread::sleep(HELD_FOR);
            conn.execute_batch("COMMIT").expect("test: release the write lock");
        });
        locked_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("test: the holder must take the lock");

        // The blocked write runs on *this* thread so the busy handler's
        // warnings land in this thread's captured subscriber.
        let started = Instant::now();
        let (result, logs) = capturing_logs(|| {
            pool.write()
                .execute("INSERT INTO items (id) VALUES (?1)", rusqlite::params![2])
        });
        let waited = started.elapsed();
        holder.join().expect("test: holder thread");

        assert!(
            result.is_ok(),
            "a lock held by another process must delay the write, never fail it: {:?}",
            result.err()
        );
        assert!(
            waited >= Duration::from_secs(1),
            "the write must have actually waited for the lock, waited {waited:?}"
        );
        assert!(
            logs.contains("locked by another connection"),
            "waiting forever is only allowed while it is observable; no warning was emitted: {logs}"
        );

        let rows: i64 = pool
            .write()
            .query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))
            .expect("test: count rows");
        assert_eq!(rows, 2, "both the holder's row and the delayed write landed");
    }

    #[test]
    fn reader_pragmas_are_applied_and_writes_are_refused() {
        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let pool = SqliteConnectionPool::builder(dir.path().join("pragma-test.db"))
            .max_readers(1)
            .reader_pragmas("PRAGMA cache_size = -4000;")
            .build()
            .expect("test: build pool");

        let reader = pool.read().expect("test: reader checkout");
        let conn = reader.connection().expect("test: reader connection");
        let cache_size: i64 = conn
            .query_row("PRAGMA cache_size", [], |row| row.get(0))
            .expect("test: reader cache_size");
        assert_eq!(cache_size, -4000, "builder pragmas must reach every reader");

        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("test: reader journal_mode");
        assert_eq!(
            journal.to_lowercase(),
            "wal",
            "the reader pool is only sound under WAL journalling"
        );

        let error = conn
            .execute_batch("CREATE TABLE nope (id INTEGER);")
            .expect_err("test: a reader must refuse to mutate the database");
        assert!(
            error.to_string().to_lowercase().contains("readonly"),
            "query_only must reject misrouted writes loudly, got: {error}"
        );
    }

    /// The bounded handler is what makes a store's error branch reachable when
    /// another process sits on the file lock. Its deadline is reconstructed from
    /// the retry count, so that arithmetic is the thing worth pinning.
    #[test]
    fn the_bounded_busy_handler_gives_up_after_its_deadline() {
        assert_eq!(cumulative_backoff_ms(0), 0);
        assert_eq!(cumulative_backoff_ms(1), 1);
        assert_eq!(cumulative_backoff_ms(2), 3, "1 + 2 ms");
        assert_eq!(
            cumulative_backoff_ms(BUSY_MAX_BACKOFF_MS + 1),
            BUSY_MAX_BACKOFF_MS * (BUSY_MAX_BACKOFF_MS + 1) / 2 + BUSY_MAX_BACKOFF_MS,
            "past the ramp every retry costs the capped sleep"
        );

        let deadline_attempts = (0u64..10_000)
            .find(|attempts| cumulative_backoff_ms(*attempts) >= BOUNDED_BUSY_WAIT_MS)
            .expect("the deadline must be reachable");
        assert!(
            !wait_for_database_lock_bounded(i32::try_from(deadline_attempts).unwrap_or(i32::MAX)),
            "past the deadline the handler must let SQLITE_BUSY through"
        );
        assert!(
            wait_for_database_lock_bounded(0),
            "before the deadline it must still wait the contention out"
        );
        assert!(
            deadline_attempts.saturating_mul(BUSY_MAX_BACKOFF_MS) >= BOUNDED_BUSY_WAIT_MS,
            "the deadline must not be reachable in fewer retries than the backoff allows"
        );
    }
}

#[cfg(test)]
pub(crate) fn probe_bounded_busy_contention() -> anyhow::Result<String> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("probe.db");
    let held = Connection::open(&path)?;
    held.execute_batch("CREATE TABLE probe(value); BEGIN IMMEDIATE;")?;
    let mut contender = Connection::open(&path)?;
    install_bounded_busy_handler(&mut contender)?;
    let _budget = BoundedBusyBudget::start();
    let error = contender
        .execute("INSERT INTO probe VALUES (1)", [])
        .expect_err("test: held writer must exhaust bounded busy wait");
    held.execute_batch("ROLLBACK;")?;
    Ok(format!("{error:#}"))
}
