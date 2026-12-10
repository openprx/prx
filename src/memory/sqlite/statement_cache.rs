//! Statement reuse on the hot write paths (mailbox delivery, message journal).
//!
//! The memory pool opens every connection for statement reuse (see
//! `SqlitePoolBuilder::reuse_statements`), so a statement taken from the
//! connection's cache runs again without being compiled. These helpers are
//! `query_row` and `execute` through that cache: same SQL, same parameters,
//! same results. A schema change still expires a cached statement, which
//! SQLite then compiles again on its next step.

use rusqlite::{CachedStatement, Connection, Params, Row};

/// `Connection::query_row` and `Connection::execute` through the
/// connection's statement cache.
pub(super) trait CachedStatements {
    /// [`Connection::query_row`] on the cached statement for `sql`.
    fn query_row_cached<T, P, F>(&self, sql: &str, params: P, f: F) -> rusqlite::Result<T>
    where
        P: Params,
        F: FnOnce(&Row<'_>) -> rusqlite::Result<T>;

    /// [`Connection::execute`] on the cached statement for `sql`.
    fn execute_cached<P: Params>(&self, sql: &str, params: P) -> rusqlite::Result<usize>;
}

impl CachedStatements for Connection {
    fn query_row_cached<T, P, F>(&self, sql: &str, params: P, f: F) -> rusqlite::Result<T>
    where
        P: Params,
        F: FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    {
        self.prepare_cached(sql)?.query_row(params, f)
    }

    fn execute_cached<P: Params>(&self, sql: &str, params: P) -> rusqlite::Result<usize> {
        let mut statement: CachedStatement<'_> = self.prepare_cached(sql)?;
        statement.execute(params)
    }
}
