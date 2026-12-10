//! The forget set: digests of the identifier-like tokens of forgotten values
//! (`forgotten_value_tokens`).
//!
//! A forget records the SHA-256 digests of its value's qualifying tokens
//! (`crate::memory::forgotten_tokens`), in the forgetting transaction, under
//! the forgotten memory's workspace and owner. The value and its tokens are
//! never stored. A context switch reads the set of its workspace and owner and
//! scrubs the handoff summary against it.

use crate::memory::forgotten_tokens::qualifying_digests;
use rusqlite::{CachedStatement, Connection, params};
use std::collections::HashSet;

/// Record the digests of `value`'s qualifying tokens for `workspace_id` and
/// `owner_id` (`None` is stored as `''`, the workspace's ownerless rows),
/// insert-or-ignore, in the caller's transaction. A memory without a workspace
/// records nothing. Returns how many digests were new.
pub(in crate::memory::sqlite) fn record(
    tx: &Connection,
    workspace_id: Option<&str>,
    owner_id: Option<&str>,
    value: &str,
) -> anyhow::Result<usize> {
    let Some(workspace_id) = workspace_id else {
        return Ok(0);
    };
    let digests = qualifying_digests(value);
    if digests.is_empty() {
        return Ok(0);
    }
    let created_at = chrono::Utc::now().to_rfc3339();
    let owner_id = owner_id.unwrap_or_default();
    let mut statement: CachedStatement<'_> = tx.prepare_cached(
        "INSERT OR IGNORE INTO forgotten_value_tokens (workspace_id, owner_id, digest, created_at)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    let mut inserted = 0_usize;
    for digest in &digests {
        inserted = inserted.saturating_add(statement.execute(params![workspace_id, owner_id, digest, created_at])?);
    }
    Ok(inserted)
}

/// The digests forgotten in `workspace_id` by `owner_id` or by no owner (`''`).
/// With no owner, only the ownerless rows.
pub(in crate::memory::sqlite) fn read(
    conn: &Connection,
    workspace_id: &str,
    owner_id: Option<&str>,
) -> anyhow::Result<HashSet<String>> {
    let mut statement = conn.prepare_cached(
        "SELECT digest FROM forgotten_value_tokens
         WHERE workspace_id = ?1 AND (owner_id = '' OR owner_id = ?2)",
    )?;
    let digests = statement
        .query_map(params![workspace_id, owner_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    Ok(digests)
}
