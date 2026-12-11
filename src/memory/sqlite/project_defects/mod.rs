//! SQLite schema migrations, key namespacing, and `ProjectDefectStore` for project coordination.

use async_trait::async_trait;
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::SqliteMemory;
use crate::memory::project_scope::{
    ProjectDefectRecord, ProjectDefectRef, ProjectDefectStore, ProjectDefectUpsert, ProjectDefectVerify,
    VerifiedProjectMemory,
};
use crate::runtime::sqlite_pool::begin_immediate;

fn table_columns(conn: &Connection, table: &str) -> anyhow::Result<std::collections::HashSet<String>> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let cols = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
    Ok(cols)
}

fn add_column_if_missing(
    conn: &Connection,
    existing: &std::collections::HashSet<String>,
    table: &str,
    col: &str,
    ddl_type: &str,
) -> anyhow::Result<()> {
    if existing.contains(col) {
        return Ok(());
    }
    let sql = format!("ALTER TABLE {table} ADD COLUMN {col} {ddl_type}");
    match conn.execute_batch(&sql) {
        Ok(()) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(err, Some(ref msg))) if msg.contains("duplicate column name") => {
            tracing::debug!(
                err = %crate::agent::diagnostics::error_class(&err),
                "Concurrent migration already added project/lineage column"
            );
            Ok(())
        }
        Err(err) => Err(anyhow::anyhow!("Failed to add {table}.{col}: {err}")),
    }
}

/// Apply idempotent `project_id`, evidence-lineage, and `project_defects` schema migrations.
pub(super) fn init_schema(conn: &Connection) -> anyhow::Result<()> {
    for table in [
        "memories",
        "documents",
        "document_chunks",
        "message_events",
        "sessions",
        "conversation_turns",
        "topics",
    ] {
        let cols = table_columns(conn, table)?;
        add_column_if_missing(conn, &cols, table, "project_id", "TEXT")?;
    }

    let mem_cols = table_columns(conn, "memories")?;
    for (col, ddl_type) in [
        ("verification_status", "TEXT"),
        ("lifecycle_state", "TEXT DEFAULT 'active'"),
        ("source_confidence", "REAL"),
        ("repo_sha", "TEXT"),
        ("worktree_path", "TEXT"),
        ("artifact_path", "TEXT"),
        ("superseded_by", "TEXT"),
    ] {
        add_column_if_missing(conn, &mem_cols, "memories", col, ddl_type)?;
    }

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_defects (
            defect_id         TEXT PRIMARY KEY,
            workspace_id      TEXT NOT NULL,
            project_id        TEXT NOT NULL,
            dedup_fingerprint TEXT NOT NULL,
            severity          TEXT NOT NULL,
            status            TEXT NOT NULL,
            title             TEXT NOT NULL,
            summary           TEXT NOT NULL,
            session_key       TEXT,
            repo_sha          TEXT,
            worktree_path     TEXT,
            artifact_path     TEXT,
            test_result       TEXT,
            fix_commit_sha    TEXT,
            created_at        TEXT NOT NULL,
            updated_at        TEXT NOT NULL,
            blocker_class     TEXT,
            verification_mode TEXT,
            qa_actor          TEXT,
            UNIQUE(workspace_id, project_id, dedup_fingerprint)
        );
        CREATE INDEX IF NOT EXISTS idx_project_defects_lookup
            ON project_defects(workspace_id, project_id, status, severity, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_memories_project_id
            ON memories(project_id, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_memories_project_lifecycle
            ON memories(project_id, lifecycle_state);
        CREATE INDEX IF NOT EXISTS idx_documents_project_id
            ON documents(workspace_id, project_id, document_id);
        CREATE INDEX IF NOT EXISTS idx_document_chunks_project_id
            ON document_chunks(workspace_id, project_id, chunk_id);
        CREATE INDEX IF NOT EXISTS idx_message_events_project_id
            ON message_events(workspace_id, project_id, id);
        CREATE INDEX IF NOT EXISTS idx_sessions_project_id
            ON sessions(project_id, updated_at DESC);
        CREATE INDEX IF NOT EXISTS idx_conversation_turns_project_id
            ON conversation_turns(project_id, session_key, id);
        CREATE INDEX IF NOT EXISTS idx_topics_project_id
            ON topics(project_id, status, updated_at DESC);",
    )?;

    let defect_cols = table_columns(conn, "project_defects")?;
    for (col, ddl_type) in [
        ("blocker_class", "TEXT"),
        ("verification_mode", "TEXT"),
        ("qa_actor", "TEXT"),
    ] {
        add_column_if_missing(conn, &defect_cols, "project_defects", col, ddl_type)?;
    }

    Ok(())
}

/// Convert a logical memory `key` into its physical `memories.key` when scoped to `project_id`.
///
/// Session snapshots (`chat_session:*`), Ramflux keys (`rf:*`), and reserved internal prefixes
/// (`self/*`, `router/*`) remain un-namespaced.
#[must_use]
pub(crate) fn physical_memory_key(key: &str, project_id: Option<&str>) -> String {
    if key.starts_with("chat_session:")
        || key.starts_with("rf:")
        || key.starts_with("self/")
        || key.starts_with("router/")
    {
        return key.to_string();
    }
    if let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) {
        let prefix = format!("proj:{pid}:");
        if key.starts_with(&prefix) {
            return key.to_string();
        }
        return format!("{prefix}{key}");
    }
    key.to_string()
}

/// Strip `proj:<pid>:` prefix back to the caller-facing logical key.
#[must_use]
pub(crate) fn strip_project_key_prefix(physical_key: &str, row_project_id: Option<&str>) -> String {
    if let Some(pid) = row_project_id.map(str::trim).filter(|s| !s.is_empty()) {
        let prefix = format!("proj:{pid}:");
        if let Some(stripped) = physical_key.strip_prefix(&prefix) {
            return stripped.to_string();
        }
    }
    if let Some(rest) = physical_key.strip_prefix("proj:")
        && let Some((_pid, logical)) = rest.split_once(':')
        && !logical.is_empty()
    {
        return logical.to_string();
    }
    physical_key.to_string()
}

/// Format recalled content when `cross_project` is enabled so project provenance is explicit.
#[must_use]
pub(crate) fn format_cross_project_content(
    content: String,
    row_project_id: Option<&str>,
    cross_project: bool,
) -> String {
    if !cross_project {
        return content;
    }
    if let Some(pid) = row_project_id.map(str::trim).filter(|s| !s.is_empty()) {
        let prefix = format!("[project:{pid}]");
        if !content.starts_with(&prefix) {
            return format!("{prefix} {content}");
        }
    }
    content
}

fn default_dedup_fingerprint(title: &str) -> String {
    let normalized: String = title
        .trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let digest = Sha256::digest(normalized.as_bytes());
    let mut out = String::with_capacity(24);
    out.push_str("fp-");
    for b in digest.iter().take(10) {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn defect_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectDefectRecord> {
    Ok(ProjectDefectRecord {
        defect_id: row.get(0)?,
        workspace_id: row.get(1)?,
        project_id: row.get(2)?,
        dedup_fingerprint: row.get(3)?,
        severity: row.get(4)?,
        status: row.get(5)?,
        title: row.get(6)?,
        summary: row.get(7)?,
        session_key: row.get(8)?,
        repo_sha: row.get(9)?,
        worktree_path: row.get(10)?,
        artifact_path: row.get(11)?,
        test_result: row.get(12)?,
        fix_commit_sha: row.get(13)?,
        blocker_class: row.get(14)?,
        verification_mode: row.get(15)?,
        qa_actor: row.get(16)?,
        created_at: row.get(17)?,
        updated_at: row.get(18)?,
    })
}

const SELECT_DEFECT_COLS: &str = "defect_id, workspace_id, project_id, dedup_fingerprint, severity, status, \
    title, summary, session_key, repo_sha, worktree_path, artifact_path, test_result, fix_commit_sha, \
    blocker_class, verification_mode, qa_actor, created_at, updated_at";

#[async_trait]
impl ProjectDefectStore for SqliteMemory {
    async fn upsert_defect(&self, input: ProjectDefectUpsert) -> anyhow::Result<(ProjectDefectRecord, bool)> {
        let pool = self.pool.clone();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<(ProjectDefectRecord, bool)> {
            let conn = pool.write();
            let tx = begin_immediate(&conn)?;
            let now = Utc::now().to_rfc3339();
            let fingerprint = input
                .dedup_fingerprint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| default_dedup_fingerprint(&input.title));

            let existing_id: Option<String> = if let Some(ref explicit_id) = input.defect_id {
                tx.query_row(
                    "SELECT defect_id FROM project_defects WHERE defect_id = ?1 AND workspace_id = ?2 AND project_id = ?3",
                    params![explicit_id, input.workspace_id, input.project_id],
                    |row| row.get(0),
                )
                .optional()?
            } else {
                tx.query_row(
                    "SELECT defect_id FROM project_defects WHERE workspace_id = ?1 AND project_id = ?2 AND dedup_fingerprint = ?3",
                    params![input.workspace_id, input.project_id, fingerprint],
                    |row| row.get(0),
                )
                .optional()?
            };

            let (defect_id, created) = if let Some(id) = existing_id {
                tx.execute(
                    "UPDATE project_defects
                     SET severity = ?1,
                         status = COALESCE(?2, status),
                         title = ?3,
                         summary = ?4,
                         session_key = COALESCE(?5, session_key),
                         repo_sha = COALESCE(?6, repo_sha),
                         worktree_path = COALESCE(?7, worktree_path),
                         artifact_path = COALESCE(?8, artifact_path),
                         test_result = COALESCE(?9, test_result),
                         fix_commit_sha = COALESCE(?10, fix_commit_sha),
                         blocker_class = COALESCE(?11, blocker_class),
                         verification_mode = COALESCE(?12, verification_mode),
                         qa_actor = COALESCE(?13, qa_actor),
                         updated_at = ?14
                     WHERE defect_id = ?15 AND workspace_id = ?16 AND project_id = ?17",
                    params![
                        input.severity,
                        input.status,
                        input.title,
                        input.summary,
                        input.session_key,
                        input.repo_sha,
                        input.worktree_path,
                        input.artifact_path,
                        input.test_result,
                        input.fix_commit_sha,
                        input.blocker_class,
                        input.verification_mode,
                        input.qa_actor,
                        now,
                        id,
                        input.workspace_id,
                        input.project_id,
                    ],
                )?;
                (id, false)
            } else {
                let id = input
                    .defect_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        let raw = uuid::Uuid::new_v4().simple().to_string();
                        let short = raw.get(..10).unwrap_or(&raw);
                        format!("def-{short}")
                    });
                let status = input.status.as_deref().unwrap_or("open");
                tx.execute(
                    "INSERT INTO project_defects (
                        defect_id, workspace_id, project_id, dedup_fingerprint, severity, status,
                        title, summary, session_key, repo_sha, worktree_path, artifact_path,
                        test_result, fix_commit_sha, blocker_class, verification_mode, qa_actor,
                        created_at, updated_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?18)",
                    params![
                        id,
                        input.workspace_id,
                        input.project_id,
                        fingerprint,
                        input.severity,
                        status,
                        input.title,
                        input.summary,
                        input.session_key,
                        input.repo_sha,
                        input.worktree_path,
                        input.artifact_path,
                        input.test_result,
                        input.fix_commit_sha,
                        input.blocker_class,
                        input.verification_mode,
                        input.qa_actor,
                        now,
                    ],
                )?;
                (id, true)
            };

            let query_sql = format!("SELECT {SELECT_DEFECT_COLS} FROM project_defects WHERE defect_id = ?1");
            let record = tx.query_row(&query_sql, params![defect_id], defect_from_row)?;
            tx.commit()?;
            Ok((record, created))
        })
        .await?
    }

    async fn verify_defect(&self, input: ProjectDefectVerify) -> anyhow::Result<Option<ProjectDefectRecord>> {
        let pool = self.pool.clone();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<Option<ProjectDefectRecord>> {
            let conn = pool.write();
            let tx = begin_immediate(&conn)?;
            let now = Utc::now().to_rfc3339();
            let changed = tx.execute(
                "UPDATE project_defects
                 SET status = ?1,
                     test_result = COALESCE(?2, test_result),
                     fix_commit_sha = COALESCE(?3, fix_commit_sha),
                     artifact_path = COALESCE(?4, artifact_path),
                     verification_mode = COALESCE(?5, verification_mode),
                     qa_actor = COALESCE(?6, qa_actor),
                     updated_at = ?7
                 WHERE defect_id = ?8 AND workspace_id = ?9 AND project_id = ?10",
                params![
                    input.status,
                    input.test_result,
                    input.fix_commit_sha,
                    input.artifact_path,
                    input.verification_mode,
                    input.qa_actor,
                    now,
                    input.defect_id,
                    input.workspace_id,
                    input.project_id,
                ],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            let query_sql = format!("SELECT {SELECT_DEFECT_COLS} FROM project_defects WHERE defect_id = ?1");
            let record = tx.query_row(&query_sql, params![input.defect_id], defect_from_row)?;
            tx.commit()?;
            Ok(Some(record))
        })
        .await?
    }

    async fn list_project_defects(
        &self,
        workspace_id: &str,
        project_id: &str,
        status_filter: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<ProjectDefectRecord>> {
        let pool = self.pool.clone();
        let workspace_id = workspace_id.to_string();
        let project_id = project_id.to_string();
        let status_filter = status_filter.map(str::to_string);
        let limit = i64::try_from(limit.clamp(1, 500)).unwrap_or(100);
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<Vec<ProjectDefectRecord>> {
            let reader = pool.read()?;
            let conn = reader.connection()?;
            let sql = format!(
                "SELECT {SELECT_DEFECT_COLS}
                 FROM project_defects
                 WHERE workspace_id = ?1
                   AND project_id = ?2
                   AND (?3 IS NULL OR status = ?3)
                 ORDER BY updated_at DESC
                 LIMIT ?4"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![workspace_id, project_id, status_filter, limit], defect_from_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
        })
        .await?
    }

    async fn list_cross_project_defect_refs(
        &self,
        workspace_id: &str,
        status_filter: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<ProjectDefectRef>> {
        let pool = self.pool.clone();
        let workspace_id = workspace_id.to_string();
        let status_filter = status_filter.map(str::to_string);
        let limit = i64::try_from(limit.clamp(1, 500)).unwrap_or(100);
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<Vec<ProjectDefectRef>> {
            let reader = pool.read()?;
            let conn = reader.connection()?;
            let mut stmt = conn.prepare(
                "SELECT defect_id, project_id, severity, status, updated_at
                 FROM project_defects
                 WHERE workspace_id = ?1
                   AND (?2 IS NULL OR status = ?2)
                 ORDER BY updated_at DESC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![workspace_id, status_filter, limit], |row| {
                Ok(ProjectDefectRef {
                    defect_id: row.get(0)?,
                    project_id: row.get(1)?,
                    severity: row.get(2)?,
                    status: row.get(3)?,
                    updated_at: row.get(4)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
        })
        .await?
    }

    async fn list_verified_project_memories(
        &self,
        workspace_id: &str,
        project_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<VerifiedProjectMemory>> {
        let pool = self.pool.clone();
        let workspace_id = workspace_id.to_string();
        let project_id = project_id.to_string();
        let limit = i64::try_from(limit.clamp(1, 500)).unwrap_or(100);
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<Vec<VerifiedProjectMemory>> {
            let reader = pool.read()?;
            let conn = reader.connection()?;
            let mut stmt = conn.prepare(
                "SELECT id, key, content, category, updated_at, repo_sha, worktree_path, artifact_path, source_event_id, project_id
                 FROM memories
                 WHERE (workspace_id = ?1 OR workspace_id IS NULL)
                   AND project_id = ?2
                   AND verification_status = 'verified'
                   AND COALESCE(lifecycle_state, 'active') = 'active'
                   AND sensitivity != 'secret'
                 ORDER BY update_seq ASC, rowid ASC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![workspace_id, project_id, limit], |row| {
                let raw_key: String = row.get(1)?;
                let row_pid: Option<String> = row.get(9)?;
                Ok(VerifiedProjectMemory {
                    id: row.get(0)?,
                    key: strip_project_key_prefix(&raw_key, row_pid.as_deref()),
                    content: row.get(2)?,
                    category: row.get(3)?,
                    updated_at: row.get(4)?,
                    repo_sha: row.get(5)?,
                    worktree_path: row.get(6)?,
                    artifact_path: row.get(7)?,
                    source_event_id: row.get(8)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
        })
        .await?
    }

    async fn has_registered_session(&self, session_key: &str) -> anyhow::Result<bool> {
        let clean = session_key.trim().to_string();
        if clean.is_empty() {
            return Ok(false);
        }
        let pool = self.pool.clone();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<bool> {
            let reader = pool.read()?;
            let conn = reader.connection()?;
            for sql in [
                "SELECT 1 FROM sessions WHERE session_key = ?1 LIMIT 1",
                "SELECT 1 FROM child_sessions WHERE key = ?1 OR session_id = ?1 LIMIT 1",
                "SELECT 1 FROM memories WHERE session_id = ?1 LIMIT 1",
                "SELECT 1 FROM message_events WHERE session_key = ?1 LIMIT 1",
            ] {
                let found: bool = conn
                    .query_row(sql, params![clean], |_| Ok(true))
                    .optional()?
                    .unwrap_or(false);
                if found {
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .await?
    }
}
