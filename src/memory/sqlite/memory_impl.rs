//! The `Memory` trait implementation; each method delegates to its domain module.

use crate::memory::principal::MemoryWriteContext;
use crate::memory::traits::{
    ChatProfile, CompactionRun, CompactionRunInput, ConversationSessionSummary, ConversationTurn, DecisionMemoryHit,
    DocumentChunkRecord, DocumentIngestInput, DocumentRecord, DocumentSearchResult, Memory, MemoryCategory,
    MemoryDraft, MemoryDraftInput, MemoryEntry, MemoryEvent, MemoryEventInput, MemoryLink, MemoryLinkInput,
    MemoryPrincipal, MemoryReadMode, MemoryStoreMetadata, MessageEvent, MessageEventInput, RetrievalTrace,
    RetrievalTraceInput, SessionContextQuery, SharedContextQuery, TranscriptHit,
};
use crate::runtime::sqlite_pool::begin_immediate;
use anyhow::Context;
use async_trait::async_trait;
use chrono::Utc;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::sync::Arc;
use uuid::Uuid;

use super::SqliteMemory;
use super::ingress_recovery;

/// Run `wal_checkpoint(TRUNCATE)` once, without the pool's unbounded busy wait.
///
/// A reader snapshot makes SQLite return `SQLITE_BUSY` or a non-zero busy
/// count. Waiting inside the handler would hold the writer until that reader
/// released it, and a turn that needs the writer to finish the read never would.
fn checkpoint_truncate(conn: &mut rusqlite::Connection) -> anyhow::Result<i64> {
    conn.busy_handler(Some(|_attempts: i32| false))?;
    let queried = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0));
    if let Err(error) = crate::runtime::sqlite_pool::install_busy_handler(conn) {
        return Err(error).context("restore sqlite busy handler");
    }
    queried.context("wal_checkpoint(TRUNCATE)")
}

/// `wal_checkpoint(TRUNCATE)` retried within `budget`: secure_delete clears
/// freed pages and TRUNCATE empties the WAL (VACUUM is unnecessary: deleted
/// content is already overwritten). The writer is dropped between attempts so
/// a turn that holds a read snapshot can finish and release it. An error when
/// the WAL still holds frames at the end of the budget.
///
/// The transcript-index purge queue is drained first, outside the budget: the
/// queued text is deleted content, so the bytes are not gone until its index
/// entries are. A drain error is returned like a failed checkpoint.
pub(super) fn truncate_wal(pool: &super::SqliteConnectionPool, budget: std::time::Duration) -> anyhow::Result<()> {
    // The queued index entries of deleted rows go first, within the budget; a
    // larger queue drains in the background and this truncation is pending.
    if !super::purge_drain::drain(pool, Some(std::time::Instant::now() + budget))?.empty {
        super::purge_drain::drain_in_background(pool);
        anyhow::bail!("the transcript index purge queue is not empty; the background purge continues");
    }
    let deadline = std::time::Instant::now() + budget;
    let mut last_busy = -1_i64;
    loop {
        let outcome = {
            let mut conn = pool.write();
            checkpoint_truncate(&mut conn)
        };
        match outcome {
            Ok(0) => return Ok(()),
            Ok(busy) => last_busy = busy,
            Err(error) => {
                if std::time::Instant::now() >= deadline {
                    return Err(error);
                }
            }
        }
        if std::time::Instant::now() >= deadline {
            anyhow::bail!("wal_checkpoint(TRUNCATE) left {last_busy} frames in the wal");
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// After a delete committed: empty the WAL of the deleted content now, or
/// leave the content-free pending mark for the next settle (AC-1b2b).
fn scrub_after_delete(pool: &super::SqliteConnectionPool) {
    match super::rf_delete::scrub(pool) {
        Ok(true) => {}
        Ok(false) => tracing::warn!(
            "deleted rf content stays in brain.db-wal until the background purge or a reader's release lets the scrub finish"
        ),
        Err(error) => tracing::warn!(
            error = %crate::agent::diagnostics::error_class(&error),
            "deleted rf content WAL scrub failed; the next settle retries"
        ),
    }
}

/// Brings `MEMORY_SNAPSHOT.md` in step with a forget that has committed. Runs
/// on the forget's blocking thread after its transaction and connection are
/// gone. A database outside a `<workspace>/memory/` directory has no
/// workspace snapshot. A failure logs one line without the key or content; the
/// forget itself has succeeded.
pub(super) fn refresh_snapshot_after_forget(db_path: &std::path::Path, key: &str) {
    let Some(memory_dir) = db_path.parent() else {
        return;
    };
    if memory_dir.file_name().is_none_or(|name| name != "memory") {
        return;
    }
    let Some(workspace_dir) = memory_dir.parent() else {
        return;
    };
    if let Err(error) = crate::memory::snapshot::refresh_after_forget(workspace_dir, key) {
        tracing::warn!(
            error = %crate::agent::diagnostics::error_class(&error),
            "memory snapshot refresh after forget failed; the snapshot may still hold the forgotten memory until the next export"
        );
    }
}

impl SqliteMemory {
    /// The unscoped forget of every row of `key`. One transaction: the prefix
    /// rows, the memories, the tool results that quoted them and the
    /// autosaved copies of their values go together or not at all.
    pub(super) async fn forget_unscoped_report(&self, key: &str) -> anyhow::Result<crate::memory::ForgetReport> {
        let pool = self.pool.clone();
        let logical_key = key.to_string();
        let active_pid = self.effective_write_project_id(key);
        let db_path = self.db_path.clone();

        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<crate::memory::ForgetReport> {
            let conn = pool.write();
            let tx = begin_immediate(&conn)?;
            let key = if let Some(ref pid) = active_pid {
                let candidate = super::project_defects::physical_memory_key(&logical_key, Some(pid));
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM memories WHERE key = ?1)",
                    params![&candidate],
                    |row| row.get(0),
                )?;
                if exists {
                    candidate
                } else {
                    let global_exists: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM memories WHERE key = ?1 AND project_id IS NULL)",
                        params![&logical_key],
                        |row| row.get(0),
                    )?;
                    if global_exists { logical_key.clone() } else { candidate }
                }
            } else {
                logical_key.clone()
            };
            let probes = super::derived_sweep::memory_probes(
                &tx,
                "SELECT workspace_id, owner_id, key, created_at FROM memories WHERE key = ?1",
                params![key],
            )?;
            let values = super::derived_sweep::value_probes(
                &tx,
                "SELECT id, workspace_id, owner_id, content FROM memories WHERE key = ?1",
                params![key],
            )?;
            let dropped = super::rf_forget::drop_prefix_rows_of(
                &tx,
                "SELECT DISTINCT workspace_id, owner_id FROM memories WHERE key = ?1",
                params![key],
            )?;
            // `key` is unique: at most one row, deleted with its own derived rows.
            let memory_id: Option<String> = tx
                .query_row("SELECT id FROM memories WHERE key = ?1", params![key], |row| row.get(0))
                .optional()?;
            let removed = match memory_id {
                Some(memory_id) => super::derived_sweep::delete_forgotten(&tx, &memory_id)?,
                None => false,
            };
            super::derived_sweep::rewrite_memory_copies(&tx, &probes, &Utc::now().to_rfc3339())?;
            let copies = super::derived_sweep::remove_value_copies(&tx, &values)?;
            tx.commit()?;
            drop(conn);
            if dropped > 0 || copies.removed > 0 {
                super::purge_drain::drain_after_commit(&pool);
            }
            if removed {
                refresh_snapshot_after_forget(&db_path, &key);
            }
            Ok(crate::memory::ForgetReport {
                removed,
                copies: Some(copies),
            })
        })
        .await?
    }

    /// Whether `run_id` belongs to the run family of a deleted rf attempt
    /// (its message or reply deleted, settled or pending).
    pub(crate) async fn rf_run_family_deleted(&self, workspace_id: &str, run_id: &str) -> anyhow::Result<bool> {
        let pool = self.pool.clone();
        let workspace_id = workspace_id.to_owned();
        let run_id = run_id.to_owned();
        crate::runtime::blocking::spawn_blocking(move || {
            let reader = pool.read()?;
            let conn = reader.connection()?;
            super::rf_delete::run_family_deleted(conn, &workspace_id, &run_id)
        })
        .await?
    }
}

#[async_trait]
impl Memory for SqliteMemory {
    fn child_session_store(&self) -> Option<&dyn crate::memory::child_sessions::ChildSessionStore> {
        Some(self)
    }

    fn recovery_repository(&self) -> Option<&dyn crate::memory::recovery_authority::RecoveryRepository> {
        Some(self)
    }

    fn sync_store(&self) -> Option<std::sync::Arc<dyn crate::memory::sync::SyncStore>> {
        Some(std::sync::Arc::new(self.clone()))
    }

    /// Built on this handle's pool with the erasure origin removed, so a store
    /// obtained from an origin view writes with no origin.
    fn sealed_row_store(&self) -> Option<std::sync::Arc<dyn crate::memory::sealed_rows::SealedRowStore>> {
        Some(std::sync::Arc::new(super::sealed_reseal::SqliteSealedRows::new(
            &self.pool,
            self.db_path.clone(),
        )))
    }

    fn agent_registry(&self) -> Option<&dyn crate::memory::agent_registry::AgentRegistry> {
        Some(self)
    }

    fn supports_agent_scope(&self) -> bool {
        true
    }

    fn with_erasure_origin(
        &self,
        origin: crate::memory::erasure::ErasureOrigin,
    ) -> anyhow::Result<std::sync::Arc<dyn Memory>> {
        let mut view = self.clone();
        view.pool = std::sync::Arc::new(self.pool.with_origin(origin));
        Ok(std::sync::Arc::new(view))
    }
    fn erasure_store(&self) -> anyhow::Result<crate::memory::erasure::SharedErasureStore> {
        Ok(self.pool.clone())
    }
    fn with_write_provenance(
        &self,
        provenance: crate::memory::write_provenance::WriteProvenance,
    ) -> anyhow::Result<std::sync::Arc<dyn Memory>> {
        let mut view = self.clone();
        view.write_provenance = Some(std::sync::Arc::new(provenance));
        Ok(std::sync::Arc::new(view))
    }

    fn with_project_scope(
        &self,
        scope: crate::memory::project_scope::ProjectScopeMode,
    ) -> Option<std::sync::Arc<dyn Memory>> {
        let mut view = self.clone();
        let resolved_scope = match scope {
            crate::memory::project_scope::ProjectScopeMode::CrossProject {
                active_project_id: None,
            } => crate::memory::project_scope::ProjectScopeMode::CrossProject {
                active_project_id: self.effective_read_scope().0,
            },
            other => other,
        };
        view.project_scope_mode = Some(resolved_scope);
        Some(std::sync::Arc::new(view))
    }

    fn with_write_lineage(
        &self,
        lineage: crate::memory::project_scope::MemoryWriteLineage,
    ) -> Option<std::sync::Arc<dyn Memory>> {
        let mut view = self.clone();
        view.write_lineage = Some(std::sync::Arc::new(lineage));
        Some(std::sync::Arc::new(view))
    }

    fn active_project_id(&self) -> Option<String> {
        self.effective_read_scope().0
    }

    fn project_defect_store(&self) -> Option<&dyn crate::memory::project_scope::ProjectDefectStore> {
        Some(self)
    }

    fn name(&self) -> &str {
        "sqlite"
    }

    async fn upsert_chat_profile_metadata(
        &self,
        channel: &str,
        chat_id: &str,
        chat_kind: &str,
        title: Option<&str>,
    ) -> anyhow::Result<()> {
        self.upsert_chat_profile_metadata_impl(channel, chat_id, chat_kind, title)
            .await
    }

    async fn update_chat_profile(
        &self,
        channel: &str,
        chat_id: &str,
        chat_kind: &str,
        purpose: Option<&str>,
        notes: Option<&str>,
        tags: Option<&[String]>,
        updated_by: &str,
    ) -> anyhow::Result<ChatProfile> {
        // The profile belongs to the conversation, not to the message whose turn
        // rewrites it: no message erase removes it.
        let pool = std::sync::Arc::new(self.pool.conversation_owned());
        let channel = channel.to_string();
        let chat_id = chat_id.to_string();
        let chat_kind = chat_kind.to_string();
        let purpose = purpose.map(str::to_string);
        let notes = notes.map(str::to_string);
        let tags_json = tags.map(serde_json::to_string).transpose()?;
        let updated_by = updated_by.to_string();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<ChatProfile> {
            let now = Utc::now().to_rfc3339();
            let id = Uuid::new_v4().to_string();
            let conn = pool.write();
            let profile = conn.query_row(
                "INSERT INTO chat_profiles
                    (id, channel, chat_id, chat_kind, title, purpose, notes, tags, updated_by, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, COALESCE(?7, '[]'), ?8, ?9, ?9)
                 ON CONFLICT(channel, chat_id) DO UPDATE SET
                    chat_kind = excluded.chat_kind,
                    purpose = COALESCE(excluded.purpose, chat_profiles.purpose),
                    notes = COALESCE(excluded.notes, chat_profiles.notes),
                    tags = COALESCE(?7, chat_profiles.tags),
                    updated_by = excluded.updated_by,
                    updated_at = excluded.updated_at
                 RETURNING id, channel, chat_id, chat_kind, title, purpose, notes, tags, updated_by, created_at, updated_at",
                params![id, channel, chat_id, chat_kind, purpose, notes, tags_json, updated_by, now],
                Self::chat_profile_from_row,
            )?;
            Ok(profile)
        })
        .await?
    }

    async fn get_chat_profile(&self, channel: &str, chat_id: &str) -> anyhow::Result<Option<ChatProfile>> {
        self.get_chat_profile_impl(channel, chat_id).await
    }

    async fn store(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        self.store_internal(key, content, category, session_id, None, None)
            .await
    }

    async fn store_with_context(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
        context: Option<&MemoryWriteContext>,
    ) -> anyhow::Result<()> {
        self.store_internal(key, content, category, session_id, context, None)
            .await
    }

    async fn mirror_operator_write(&self, key: &str, content: &str, category: &MemoryCategory) -> anyhow::Result<()> {
        self.mirror_operator_write_impl(key, content, category).await
    }

    async fn store_with_metadata(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
        metadata: MemoryStoreMetadata,
    ) -> anyhow::Result<()> {
        self.store_internal(key, content, category, session_id, None, Some(metadata))
            .await
    }

    async fn store_with_context_and_metadata(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
        context: Option<&MemoryWriteContext>,
        metadata: MemoryStoreMetadata,
    ) -> anyhow::Result<()> {
        self.store_internal(key, content, category, session_id, context, Some(metadata))
            .await
    }

    async fn recall(&self, query: &str, limit: usize, session_id: Option<&str>) -> anyhow::Result<Vec<MemoryEntry>> {
        self.recall_impl(query, limit, session_id).await
    }

    async fn recall_with_context(
        &self,
        query: &str,
        limit: usize,
        session_id: Option<&str>,
        context: Option<&MemoryWriteContext>,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        self.recall_with_context_impl(query, limit, session_id, context).await
    }

    async fn read_router_history(
        &self,
        evidence: crate::memory::router_history::RouterHistoryReadEvidence,
        deadline: std::time::Instant,
    ) -> anyhow::Result<crate::memory::router_history::RouterHistoryRead> {
        self.router_history_read(evidence, deadline).await
    }

    async fn commit_router_history(
        &self,
        evidence: &crate::memory::router_history::RouterHistoryWriteEvidence,
        deadline: std::time::Instant,
    ) -> anyhow::Result<crate::memory::router_history::RouterHistoryCommitReceipt> {
        self.router_history_commit(evidence, deadline).await
    }

    async fn read_router_learning(
        &self,
        evidence: &crate::memory::traits::RouterLearningEvidence,
        deadline: std::time::Instant,
    ) -> anyhow::Result<crate::memory::traits::RouterLearningRead> {
        self.router_learning_transaction(evidence, None, deadline)
            .await
            .map(|(read, _)| read)
    }

    async fn commit_router_learning(
        &self,
        evidence: &crate::memory::traits::RouterLearningEvidence,
        expected_version: i64,
        next: &crate::memory::traits::RouterLearningSnapshot,
        deadline: std::time::Instant,
    ) -> anyhow::Result<crate::memory::traits::RouterLearningCommit> {
        let (read, conflict) = self
            .router_learning_transaction(evidence, Some((expected_version, next.clone())), deadline)
            .await?;
        if conflict {
            Ok(crate::memory::traits::RouterLearningCommit::Conflict)
        } else {
            Ok(crate::memory::traits::RouterLearningCommit::Committed(
                read.snapshot.context("Router committed snapshot missing")?,
            ))
        }
    }

    async fn count_rehearsal_hits(
        &self,
        query: &str,
        limit: u8,
        context: &MemoryWriteContext,
        deadline: std::time::Instant,
    ) -> anyhow::Result<u32> {
        self.count_rehearsal_hits_impl(query, limit, context, deadline).await
    }

    async fn retrieve_decision_memory(
        &self,
        query: &str,
        limit: u8,
        context: &MemoryWriteContext,
        session_id: Option<&str>,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Vec<DecisionMemoryHit>> {
        self.retrieve_decision_memory_impl(query, limit, context, session_id, deadline)
            .await
    }

    async fn recall_with_context_mode(
        &self,
        query: &str,
        limit: usize,
        session_id: Option<&str>,
        context: Option<&MemoryWriteContext>,
        mode: MemoryReadMode,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        self.recall_with_context_mode_impl(query, limit, session_id, context, mode)
            .await
    }

    async fn get(&self, key: &str) -> anyhow::Result<Option<MemoryEntry>> {
        self.get_impl(key).await
    }

    async fn get_with_context(
        &self,
        key: &str,
        context: Option<&MemoryWriteContext>,
    ) -> anyhow::Result<Option<MemoryEntry>> {
        self.get_with_context_impl(key, context).await
    }

    async fn get_with_context_mode(
        &self,
        key: &str,
        context: Option<&MemoryWriteContext>,
        mode: MemoryReadMode,
    ) -> anyhow::Result<Option<MemoryEntry>> {
        self.get_with_context_mode_impl(key, context, mode).await
    }

    async fn list(
        &self,
        category: Option<&MemoryCategory>,
        session_id: Option<&str>,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        self.list_impl(category, session_id).await
    }

    async fn list_key_prefix(&self, prefix: &str, limit: usize) -> anyhow::Result<Vec<MemoryEntry>> {
        let pool = self.pool.clone();
        let prefix = prefix.to_string();
        let (active_pid, cross_project) = self.effective_read_scope();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<Vec<MemoryEntry>> {
            let reader = pool.read()?;
            let conn = reader.connection()?;
            let escaped = prefix.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            let pattern = format!("{escaped}%");
            let row_mapper = |row: &rusqlite::Row<'_>| -> rusqlite::Result<MemoryEntry> {
                let raw_key: String = row.get(1)?;
                let raw_content: String = row.get(2)?;
                let row_pid: Option<String> = row.get(11)?;
                Ok(MemoryEntry {
                    origin: crate::memory::traits::MemoryEntryOrigin::Stored,
                    source_event_id: None,
                    id: row.get(0)?,
                    key: super::project_defects::strip_project_key_prefix(&raw_key, row_pid.as_deref()),
                    content: super::project_defects::format_cross_project_content(
                        raw_content,
                        row_pid.as_deref(),
                        cross_project,
                    ),
                    category: Self::str_to_category(&row.get::<_, String>(3)?),
                    timestamp: row.get(4)?,
                    session_id: row.get(5)?,
                    score: None,
                    tags: None,
                    access_count: None,
                    useful_count: row.get(6)?,
                    source: row.get(7)?,
                    source_confidence: row.get(8)?,
                    verification_status: row
                        .get::<_, Option<String>>(9)?
                        .as_deref()
                        .and_then(crate::memory::traits::VerificationStatus::from_db),
                    lifecycle_state: row
                        .get::<_, Option<String>>(10)?
                        .as_deref()
                        .and_then(crate::memory::traits::LifecycleState::from_db),
                    compressed_from: None,
                })
            };

            let reserved_prefix = prefix.starts_with("chat_session:")
                || prefix.starts_with("rf:")
                || prefix.starts_with("self/")
                || prefix.starts_with("router/")
                || prefix.starts_with("proj:");
            if !cross_project
                && !reserved_prefix
                && let Some(ref pid) = active_pid
            {
                let proj_escaped = pid.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
                let proj_pattern = format!("proj:{proj_escaped}:{escaped}%");
                let mut stmt = conn.prepare(
                    "SELECT id, key, content, category, created_at, session_id, useful_count,
                            source, source_confidence, verification_status, lifecycle_state, project_id
                     FROM memories
                     WHERE ((key LIKE ?1 ESCAPE '\\' AND project_id IS NULL)
                            OR (key LIKE ?2 ESCAPE '\\' AND project_id = ?3))
                       AND COALESCE(lifecycle_state, 'active') = 'active'
                     ORDER BY created_at ASC LIMIT ?4",
                )?;
                let rows = stmt.query_map(rusqlite::params![pattern, proj_pattern, pid, limit], row_mapper)?;
                return rows.collect::<rusqlite::Result<Vec<_>>>().map_err(anyhow::Error::from);
            }

            let mut stmt = conn.prepare(
                "SELECT id, key, content, category, created_at, session_id, useful_count,
                        source, source_confidence, verification_status, lifecycle_state, project_id
                 FROM memories
                 WHERE key LIKE ?1 ESCAPE '\\'
                   AND COALESCE(lifecycle_state, 'active') = 'active'
                 ORDER BY created_at ASC LIMIT ?2",
            )?;
            let rows = stmt.query_map(rusqlite::params![pattern, limit], row_mapper)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(anyhow::Error::from)
        })
        .await?
    }

    /// Newest `core` memories of the principal's owner and agent partition.
    ///
    /// Partition rule is `partition_conjunct`, the one the other reads use. A
    /// principal without `agent_partition` is read as the Main partition
    /// (`ma_scope_id IS NULL` or a Main scope of the workspace), never as all
    /// agents: a named agent's rows are visible only to a principal that
    /// carries that agent's partition. NULL-workspace rows (written before the
    /// fix that stores the write context's workspace) count as this workspace's rows.
    async fn newest_core_entries(&self, principal: &MemoryPrincipal, limit: usize) -> anyhow::Result<Vec<MemoryEntry>> {
        let Some(owner) = principal.owner_id.clone() else {
            return Ok(Vec::new());
        };
        let workspace = principal.workspace_id.clone();
        let partition = principal
            .agent_partition
            .clone()
            .unwrap_or_else(|| crate::memory::AgentPartition {
                workspace_id: workspace.clone(),
                owner_id: owner.clone(),
                key: crate::memory::PartitionKey::Main,
            });
        // A partition of another owner or workspace cannot be read under this
        // principal's filter; refuse to mix the two rather than widen the read.
        if partition.owner_id != owner || partition.workspace_id != workspace {
            return Ok(Vec::new());
        }
        let pool = self.pool.clone();
        let (active_pid, cross_project) = self.effective_read_scope();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<Vec<MemoryEntry>> {
            let reader = pool.read()?;
            let conn = reader.connection()?;
            let (partition_sql, partition_values) = super::events::partition_conjunct(
                super::events::MA_SCOPE_COLUMN,
                Some(&partition),
                super::events::numbered_placeholders(3),
            );
            let mut next_marker = 3 + partition_values.len();
            let project_sql = if !cross_project && active_pid.is_some() {
                let m = next_marker;
                next_marker += 1;
                format!(" AND (project_id = ?{m} OR project_id IS NULL)")
            } else {
                String::new()
            };
            let limit_marker = next_marker;
            let sql = format!(
                "SELECT id, key, content, category, created_at, session_id, useful_count,
                        source, source_confidence, verification_status, lifecycle_state, project_id
                 FROM memories
                 WHERE category = 'core' AND sensitivity = 'normal'
                   AND COALESCE(lifecycle_state, 'active') = 'active'
                   AND (workspace_id IS ?1 OR workspace_id IS NULL) AND owner_id = ?2{partition_sql}{project_sql}
                 ORDER BY update_seq DESC LIMIT ?{limit_marker}"
            );
            let mut values: Vec<rusqlite::types::Value> = vec![
                rusqlite::types::Value::from(workspace),
                rusqlite::types::Value::from(owner),
            ];
            values.extend(partition_values.into_iter().map(rusqlite::types::Value::from));
            if !cross_project && let Some(ref pid) = active_pid {
                values.push(rusqlite::types::Value::from(pid.clone()));
            }
            values.push(rusqlite::types::Value::from(limit));
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(values), |row| {
                let raw_key: String = row.get(1)?;
                let raw_content: String = row.get(2)?;
                let row_pid: Option<String> = row.get(11)?;
                Ok(MemoryEntry {
                    origin: crate::memory::traits::MemoryEntryOrigin::Stored,
                    source_event_id: None,
                    id: row.get(0)?,
                    key: super::project_defects::strip_project_key_prefix(&raw_key, row_pid.as_deref()),
                    content: super::project_defects::format_cross_project_content(
                        raw_content,
                        row_pid.as_deref(),
                        cross_project,
                    ),
                    category: Self::str_to_category(&row.get::<_, String>(3)?),
                    timestamp: row.get(4)?,
                    session_id: row.get(5)?,
                    score: None,
                    tags: None,
                    access_count: None,
                    useful_count: row.get(6)?,
                    source: row.get(7)?,
                    source_confidence: row.get(8)?,
                    verification_status: row
                        .get::<_, Option<String>>(9)?
                        .as_deref()
                        .and_then(crate::memory::traits::VerificationStatus::from_db),
                    lifecycle_state: row
                        .get::<_, Option<String>>(10)?
                        .as_deref()
                        .and_then(crate::memory::traits::LifecycleState::from_db),
                    compressed_from: None,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(anyhow::Error::from)
        })
        .await?
    }

    async fn list_owner_ids(
        &self,
        category: &MemoryCategory,
    ) -> anyhow::Result<Option<std::collections::HashMap<String, Option<String>>>> {
        self.list_owner_ids_impl(category).await
    }

    async fn forget(&self, key: &str) -> anyhow::Result<bool> {
        Ok(self.forget_unscoped_report(key).await?.removed)
    }

    async fn forgotten_token_digests(
        &self,
        workspace_id: &str,
        owner_id: Option<&str>,
    ) -> anyhow::Result<std::collections::HashSet<String>> {
        let pool = self.pool.clone();
        let workspace_id = workspace_id.to_owned();
        let owner_id = owner_id.map(str::to_owned);
        crate::runtime::blocking::spawn_blocking(move || {
            let reader = pool.read()?;
            let conn = reader.connection()?;
            super::derived_sweep::read_forgotten_digests(conn, &workspace_id, owner_id.as_deref())
        })
        .await?
    }

    async fn delete_session_prefix_row(&self, row_id: i64) -> anyhow::Result<usize> {
        let pool = self.pool.clone();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<usize> {
            let conn = pool.write();
            let deleted = conn.execute(
                "DELETE FROM message_events WHERE id = ?1 AND event_type = ?2",
                params![row_id, crate::memory::branch_copy::SESSION_PREFIX_EVENT_TYPE],
            )?;
            drop(conn);
            if deleted > 0 {
                super::purge_drain::drain_after_commit(&pool);
            }
            Ok(deleted)
        })
        .await?
    }

    async fn forget_message_idempotency(&self, idempotency_key: &str) -> anyhow::Result<usize> {
        let pool = self.pool.clone();
        let key = idempotency_key.to_string();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<usize> {
            let conn = pool.write();
            conn.execute_batch("PRAGMA secure_delete = ON")?;
            // Reads the schema, then deletes: a write transaction.
            let tx = begin_immediate(&conn)?;
            let has_ingress: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='ingress_recovery')",
                [],
                |row| row.get(0),
            )?;
            if has_ingress {
                tx.execute(
                    "DELETE FROM ingress_recovery WHERE input_key = ?1
                OR input_event_id IN (SELECT event_id FROM message_events WHERE idempotency_key=?1)
                OR evidence_event_id IN (SELECT event_id FROM message_events WHERE idempotency_key=?1)",
                    params![key],
                )?;
            }
            let affected = tx.execute("DELETE FROM message_events WHERE idempotency_key=?1", params![key])?;
            tx.commit()?;
            drop(conn);
            if affected > 0 {
                super::purge_drain::drain_after_commit(&pool);
            }
            Ok(affected)
        })
        .await?
    }

    async fn checkpoint_wal(&self) -> anyhow::Result<()> {
        let pool = self.pool.clone();
        crate::runtime::blocking::spawn_blocking(move || truncate_wal(&pool, std::time::Duration::from_secs(4))).await?
    }

    async fn forget_with_context(&self, key: &str, context: Option<&MemoryWriteContext>) -> anyhow::Result<bool> {
        Ok(self.forget_with_context_impl(key, context).await?.removed)
    }

    async fn forget_in_partition(&self, key: &str, context: &MemoryWriteContext) -> anyhow::Result<bool> {
        Ok(self.forget_in_partition_impl(key, context).await?.removed)
    }

    async fn forget_reporting(
        &self,
        key: &str,
        context: Option<&MemoryWriteContext>,
        in_partition: bool,
    ) -> anyhow::Result<crate::memory::ForgetReport> {
        match (in_partition, context) {
            (true, Some(context)) => self.forget_in_partition_impl(key, context).await,
            _ => self.forget_with_context_impl(key, context).await,
        }
    }

    async fn move_to_trash(&self, key: &str, reason: &str, grace_days: u32) -> anyhow::Result<Option<String>> {
        self.move_to_trash_impl(key, reason, grace_days).await
    }

    async fn create_evolution_proposal(
        &self,
        draft: crate::self_system::evolution::EvolutionProposalDraft,
    ) -> anyhow::Result<String> {
        self.create_evolution_proposal_impl(draft).await
    }

    async fn list_evolution_proposals(
        &self,
        principal: &MemoryPrincipal,
        filter: crate::self_system::evolution::ProposalFilter,
    ) -> anyhow::Result<Vec<crate::self_system::evolution::EvolutionProposalDraft>> {
        self.list_evolution_proposals_impl(principal, filter).await
    }

    async fn get_evolution_proposal(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
    ) -> anyhow::Result<Option<crate::self_system::evolution::EvolutionProposalDraft>> {
        self.get_evolution_proposal_impl(principal, draft_id).await
    }

    async fn update_evolution_proposal_status(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
        update: crate::self_system::evolution::ProposalStatusUpdate,
    ) -> anyhow::Result<()> {
        self.update_evolution_proposal_status_impl(principal, draft_id, update)
            .await
    }

    async fn append_evolution_proposal_event(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
        event_type: &str,
        actor: &str,
        payload_json: Option<&str>,
    ) -> anyhow::Result<()> {
        self.append_evolution_proposal_event_impl(principal, draft_id, event_type, actor, payload_json)
            .await
    }

    async fn increment_useful_count(&self, id: &str) -> anyhow::Result<()> {
        self.increment_useful_count_impl(id).await
    }

    async fn count(&self) -> anyhow::Result<usize> {
        let pool = self.pool.clone();

        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<usize> {
            let reader = pool.read()?;
            let conn = reader.connection()?;
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM memories", [], |row| row.get(0))?;
            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
            Ok(count as usize)
        })
        .await?
    }

    async fn create_conversation_session(&self, session_key: &str, owner_id: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !session_key.is_empty() && !owner_id.is_empty(),
            "session identity is empty"
        );
        let pool = self.pool.clone();
        let session_key = session_key.to_owned();
        let owner_id = owner_id.to_owned();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<()> {
            let now = Utc::now().to_rfc3339();
            let conn = pool.write();
            conn.execute(
                "INSERT INTO sessions
                (session_key, channel, sender, owner_id, created_at, updated_at, message_count, last_message_preview)
                VALUES (?1, 'console', ?2, ?2, ?3, ?3, 0, '')",
                params![session_key, owner_id, now],
            )?;
            Ok(())
        })
        .await?
    }

    async fn claim_conversation_session(
        &self,
        session_key: &str,
        owner_id: &str,
    ) -> anyhow::Result<crate::memory::SessionClaim> {
        anyhow::ensure!(
            !session_key.is_empty() && !owner_id.is_empty(),
            "session identity is empty"
        );
        let pool = self.pool.clone();
        let session_key = session_key.to_owned();
        let owner_id = owner_id.to_owned();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<crate::memory::SessionClaim> {
            let now = Utc::now().to_rfc3339();
            let conn = pool.write();
            let tx = rusqlite::Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
            let inserted = tx.execute(
                "INSERT INTO sessions
                (session_key, channel, sender, owner_id, created_at, updated_at, message_count, last_message_preview)
                VALUES (?1, 'rf', ?2, ?2, ?3, ?3, 0, '')
                ON CONFLICT(session_key) DO NOTHING",
                params![session_key, owner_id, now],
            )?;
            let claim = if inserted == 1 {
                super::sync_journal::session_created(&tx, &session_key, &owner_id)?;
                crate::memory::SessionClaim::Created
            } else {
                let (channel, owner): (String, Option<String>) = tx.query_row(
                    "SELECT channel, owner_id FROM sessions WHERE session_key = ?1",
                    params![session_key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if channel == crate::memory::CALLER_KEYED_SESSION_CHANNEL && owner.as_deref() == Some(owner_id.as_str())
                {
                    crate::memory::SessionClaim::Existing
                } else {
                    crate::memory::SessionClaim::OtherOwner
                }
            };
            tx.commit()?;
            Ok(claim)
        })
        .await?
    }

    async fn conversation_session_owner(
        &self,
        session_key: &str,
    ) -> anyhow::Result<Option<crate::memory::ConversationSessionOwner>> {
        use rusqlite::OptionalExtension;
        let pool = self.pool.clone();
        let session_key = session_key.to_owned();
        crate::runtime::blocking::spawn_blocking(
            move || -> anyhow::Result<Option<crate::memory::ConversationSessionOwner>> {
                let reader = pool.read()?;
                let conn = reader.connection()?;
                Ok(conn
                    .query_row(
                        "SELECT channel, owner_id FROM sessions WHERE session_key = ?1",
                        params![session_key],
                        |row| {
                            Ok(crate::memory::ConversationSessionOwner {
                                channel: row.get(0)?,
                                owner_id: row.get(1)?,
                            })
                        },
                    )
                    .optional()?)
            },
        )
        .await?
    }

    #[allow(clippy::too_many_arguments)]
    async fn append_conversation_turn(
        &self,
        session_key: &str,
        channel: &str,
        sender: &str,
        role: &str,
        content: &str,
        timestamp: Option<&str>,
        message_id: Option<&str>,
        owner_id: Option<&str>,
        agent_partition: Option<&crate::memory::AgentPartition>,
    ) -> anyhow::Result<()> {
        let pool = self.pool.clone();
        let session_key = session_key.to_string();
        let channel = channel.to_string();
        let sender = sender.to_string();
        let role = role.to_string();
        let content = content.to_string();
        let timestamp = Self::normalize_conversation_timestamp(timestamp);
        let message_id = message_id.map(str::to_string);
        let owner_id = owner_id
            .map(str::to_string)
            .or_else(|| Some(format!("legacy:{session_key}")));
        let preview = Self::conversation_preview(&content);
        let (turn_project_id, _) = self.effective_read_scope();
        let named = matches!(
            agent_partition.map(|partition| &partition.key),
            Some(crate::memory::PartitionKey::Named { .. })
        );

        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<()> {
            let conn = pool.write();
            let tx = rusqlite::Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO sessions (
                    session_key,
                    channel,
                    sender,
                    owner_id,
                    project_id,
                    created_at,
                    updated_at,
                    message_count,
                    last_message_preview
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, 1, ?7)
                 ON CONFLICT(session_key) DO UPDATE SET
                    channel = excluded.channel,
                    sender = excluded.sender,
                    owner_id = COALESCE(excluded.owner_id, sessions.owner_id),
                    project_id = COALESCE(excluded.project_id, sessions.project_id),
                    updated_at = excluded.updated_at,
                    message_count = COALESCE(sessions.message_count, 0) + 1,
                    last_message_preview = excluded.last_message_preview",
                params![
                    &session_key,
                    &channel,
                    &sender,
                    owner_id.as_deref(),
                    turn_project_id.as_deref(),
                    &timestamp,
                    &preview
                ],
            )?;
            let inherited_scope: Option<String> = if let Some(parent) = message_id.as_deref() {
                let mut statement = tx.prepare("SELECT ma_scope_id FROM message_events WHERE event_id = ?1")?;
                let parents: Vec<Option<String>> = statement
                    .query_map([parent], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                match parents.as_slice() {
                    [Some(scope)] => Some(scope.clone()),
                    [None] | [] if named => return Err(crate::memory::AgentScopeRefused.into()),
                    [None] | [] => None,
                    _ => return Err(crate::memory::AgentScopeRefused.into()),
                }
            } else if named {
                return Err(crate::memory::AgentScopeRefused.into());
            } else {
                None
            };
            tx.execute(
                "INSERT INTO conversation_turns (session_key, owner_id, project_id, role, content, timestamp, message_id, ma_scope_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    &session_key,
                    owner_id.as_deref(),
                    turn_project_id.as_deref(),
                    &role,
                    &content,
                    &timestamp,
                    message_id.as_deref(),
                    inherited_scope
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await?
    }

    async fn project_console_message(&self, event: &MessageEvent) -> anyhow::Result<()> {
        self.project_console_message_with_deadline(event, None).await
    }

    async fn list_console_terminal_events(
        &self,
        workspace_id: &str,
        session_key: &str,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.list_console_terminal_events_impl(workspace_id, session_key, after_id, limit)
            .await
    }

    async fn list_conversation_sessions(
        &self,
        limit: usize,
        offset: usize,
        channel: Option<&str>,
    ) -> anyhow::Result<Vec<ConversationSessionSummary>> {
        self.list_conversation_sessions_impl(limit, offset, channel).await
    }

    async fn list_owner_conversation_sessions(
        &self,
        owner_id: &str,
        limit: usize,
        offset: usize,
        channel: Option<&str>,
    ) -> anyhow::Result<Vec<ConversationSessionSummary>> {
        self.list_owner_conversation_sessions_impl(owner_id, limit, offset, channel)
            .await
    }

    async fn conversation_turn_agent_keys(
        &self,
        turn_ids: &[i64],
    ) -> anyhow::Result<std::collections::HashMap<i64, String>> {
        self.conversation_turn_agent_keys_impl(turn_ids).await
    }

    async fn get_conversation_session(&self, session_key: &str) -> anyhow::Result<Option<ConversationSessionSummary>> {
        self.get_conversation_session_impl(session_key).await
    }

    async fn list_conversation_turns(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        limit: usize,
        offset: usize,
    ) -> anyhow::Result<Vec<ConversationTurn>> {
        self.list_conversation_turns_ordered(principal, session_key, limit, offset, false)
            .await
    }

    async fn list_console_conversation_turns(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        limit: usize,
        offset: usize,
    ) -> anyhow::Result<Vec<ConversationTurn>> {
        self.list_conversation_turns_ordered(principal, session_key, limit, offset, true)
            .await
    }

    async fn session_transcript_rows(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.session_transcript_rows_impl(principal, session_key, limit).await
    }

    async fn load_recent_conversation_histories(
        &self,
        principal: &MemoryPrincipal,
        max_turns_per_session: usize,
        max_sessions: usize,
    ) -> anyhow::Result<std::collections::HashMap<String, Vec<ConversationTurn>>> {
        self.load_recent_conversation_histories_impl(principal, max_turns_per_session, max_sessions)
            .await
    }

    fn workspace_dir(&self) -> Option<std::path::PathBuf> {
        self.db_workspace_dir()
    }

    async fn acquire_ingress_lifetime(
        &self,
        workspace_id: &str,
        token: &str,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Arc<dyn crate::memory::ingress_recovery::IngressLifetime>> {
        self.acquire_ingress_lifetime_impl(workspace_id, token, deadline).await
    }

    async fn append_ingress_input(
        &self,
        input: MessageEventInput,
        capsule: crate::memory::ingress_recovery::IngressCapsule,
        lifetime: Arc<dyn crate::memory::ingress_recovery::IngressLifetime>,
        deadline: std::time::Instant,
        attestation: Option<crate::memory::ingress_recovery::IngressAttestation>,
    ) -> anyhow::Result<crate::memory::ingress_recovery::IngressAppendOutcome> {
        self.append_ingress_input_impl(input, capsule, lifetime, deadline, attestation, None)
            .await
    }

    async fn append_ingress_input_admitting(
        &self,
        input: MessageEventInput,
        capsule: crate::memory::ingress_recovery::IngressCapsule,
        lifetime: Arc<dyn crate::memory::ingress_recovery::IngressLifetime>,
        deadline: std::time::Instant,
        attestation: Option<crate::memory::ingress_recovery::IngressAttestation>,
        admission: crate::memory::RfAdmission,
    ) -> anyhow::Result<crate::memory::ingress_recovery::IngressAppendOutcome> {
        self.append_ingress_input_impl(input, capsule, lifetime, deadline, attestation, Some(admission))
            .await
    }

    async fn append_message_event_admitting(
        &self,
        input: MessageEventInput,
        admission: crate::memory::RfAdmission,
    ) -> anyhow::Result<MessageEvent> {
        Box::pin(self.append_attested_event(input, None, None, Some(admission)))
            .await?
            .map(|(event, _)| event)
            .ok_or_else(|| anyhow::anyhow!("an admitted rf input hit a tombstoned key"))
    }

    async fn rf_message_attempt(
        &self,
        workspace_id: &str,
        lookup: crate::memory::RfAttemptLookup,
    ) -> anyhow::Result<Option<crate::memory::RfAttempt>> {
        let pool = self.pool.clone();
        let workspace_id = workspace_id.to_owned();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<Option<crate::memory::RfAttempt>> {
            let reader = pool.read()?;
            let conn = reader.connection()?;
            super::rf_messages::read(conn, &workspace_id, &lookup)
        })
        .await?
    }

    async fn rf_run_readback(
        &self,
        workspace_id: &str,
        owner_id: &str,
        session_key: &str,
        run_id: &str,
    ) -> anyhow::Result<Option<crate::memory::rf_messages::RfRunReadback>> {
        let pool = self.pool.clone();
        let key = [workspace_id, owner_id, session_key, run_id].map(str::to_owned);
        crate::runtime::blocking::spawn_blocking(
            move || -> anyhow::Result<Option<crate::memory::rf_messages::RfRunReadback>> {
                let reader = pool.read()?;
                let conn = reader.connection()?;
                let [workspace_id, owner_id, session_key, run_id] = &key;
                super::rf_messages::readback(conn, workspace_id, owner_id, session_key, run_id)
            },
        )
        .await?
    }

    async fn rf_history_ids(
        &self,
        workspace_id: &str,
        owner_id: &str,
        event_ids: &[String],
    ) -> anyhow::Result<std::collections::HashMap<String, crate::memory::rf_messages::RfHistoryIds>> {
        if event_ids.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let pool = self.pool.clone();
        let workspace_id = workspace_id.to_owned();
        let owner_id = owner_id.to_owned();
        let event_ids = serde_json::to_string(event_ids)?;
        crate::runtime::blocking::spawn_blocking(
            move || -> anyhow::Result<std::collections::HashMap<String, crate::memory::rf_messages::RfHistoryIds>> {
                let reader = pool.read()?;
                let conn = reader.connection()?;
                super::rf_messages::history_ids(conn, &workspace_id, &owner_id, &event_ids)
            },
        )
        .await?
    }

    async fn interrupt_rf_run(
        &self,
        workspace_id: &str,
        owner_id: &str,
        run_id: &str,
        restartable: bool,
    ) -> anyhow::Result<bool> {
        let pool = self.pool.clone();
        let (workspace_id, owner_id, run_id) = (workspace_id.to_owned(), owner_id.to_owned(), run_id.to_owned());
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<bool> {
            let conn = pool.write();
            super::rf_messages::interrupt_run(&conn, &workspace_id, &owner_id, &run_id, restartable)
        })
        .await?
    }

    async fn rf_delete_message(
        &self,
        request: crate::memory::RfMessageDelete,
    ) -> anyhow::Result<Vec<crate::memory::RfDeletedAgent>> {
        let pool = self.pool.clone();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<Vec<crate::memory::RfDeletedAgent>> {
            let deleted = super::rf_delete::delete_message(&pool.write(), &request)?;
            if !deleted.is_empty() {
                scrub_after_delete(&pool);
            }
            Ok(deleted)
        })
        .await?
    }

    async fn rf_delete_reply(
        &self,
        workspace_id: &str,
        owner_id: &str,
        session_key: &str,
        run_id: &str,
        forget_writes: bool,
        live_runs: Vec<String>,
    ) -> anyhow::Result<crate::memory::RfReplyDelete> {
        let pool = self.pool.clone();
        let (workspace_id, owner_id, session_key, run_id) = (
            workspace_id.to_owned(),
            owner_id.to_owned(),
            session_key.to_owned(),
            run_id.to_owned(),
        );
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<crate::memory::RfReplyDelete> {
            let outcome = super::rf_delete::delete_reply(
                &pool.write(),
                &workspace_id,
                &owner_id,
                &session_key,
                &run_id,
                forget_writes,
                &live_runs,
            )?;
            if matches!(outcome, crate::memory::RfReplyDelete::Deleted { .. }) {
                scrub_after_delete(&pool);
            }
            Ok(outcome)
        })
        .await?
    }

    async fn rf_settle_deleted(
        &self,
        workspace_id: &str,
        owner_id: &str,
        session_key: &str,
        live_runs: Vec<String>,
    ) -> anyhow::Result<bool> {
        let pool = self.pool.clone();
        let (workspace_id, owner_id, session_key) =
            (workspace_id.to_owned(), owner_id.to_owned(), session_key.to_owned());
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<bool> {
            let pending = super::rf_delete::settle(&pool.write(), &workspace_id, &owner_id, &session_key, &live_runs)?;
            // Also finishes a scrub an earlier delete could not complete.
            scrub_after_delete(&pool);
            Ok(pending)
        })
        .await?
    }

    async fn rf_settle_deleted_workspace(&self, workspace_id: &str, live_runs: Vec<String>) -> anyhow::Result<()> {
        let pool = self.pool.clone();
        let workspace_id = workspace_id.to_owned();
        crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<()> {
            super::rf_delete::settle_workspace(&pool.write(), &workspace_id, &live_runs)?;
            scrub_after_delete(&pool);
            Ok(())
        })
        .await?
    }

    async fn scrub_deleted_wal(&self) -> anyhow::Result<bool> {
        let pool = self.pool.clone();
        crate::runtime::blocking::spawn_blocking(move || super::rf_delete::scrub(&pool)).await?
    }

    async fn list_rf_history_turns(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        limit: usize,
        offset: usize,
    ) -> anyhow::Result<Vec<crate::memory::RfHistoryTurn>> {
        self.list_rf_history_turns_impl(principal, session_key, limit, offset)
            .await
    }

    async fn list_ingress_recovery_candidates(
        &self,
        scope: &crate::memory::ingress_recovery::IngressRecoveryScope,
        current: Arc<dyn crate::memory::ingress_recovery::IngressLifetime>,
        phase: crate::memory::ingress_recovery::IngressRecoveryScan,
        after_id: i64,
        limit: usize,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Vec<crate::memory::ingress_recovery::IngressRecoveryCandidate>> {
        ingress_recovery::list(
            self.pool.clone(),
            scope.clone(),
            current,
            phase,
            after_id,
            limit,
            deadline,
        )
        .await
    }

    async fn read_ingress_event(
        &self,
        scope: &crate::memory::ingress_recovery::IngressRecoveryScope,
        lookup: &crate::memory::ingress_recovery::IngressEventLookup,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Option<MessageEvent>> {
        ingress_recovery::read_event(self.pool.clone(), scope.clone(), lookup.clone(), deadline).await
    }

    async fn claim_ingress_recovery(
        &self,
        workspace_id: &str,
        token: &str,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Option<crate::memory::ingress_recovery::IngressRecoveryClaim>> {
        Ok(ingress_recovery::acquire(
            self.pool.clone(),
            self.db_path.clone(),
            workspace_id.to_owned(),
            token.to_owned(),
            deadline,
            true,
        )
        .await?
        .map(|lifetime| crate::memory::ingress_recovery::IngressRecoveryClaim { lifetime }))
    }

    async fn commit_ingress_recovery(
        &self,
        commit: crate::memory::ingress_recovery::IngressRecoveryCommit,
    ) -> anyhow::Result<MessageEvent> {
        // Bound the caller-owned evidence before duplicating it for the shared
        // append path; the blocking transaction rechecks scope and authority.
        ingress_recovery::validate_input_bounds(&commit.evidence)?;
        self.append_event_with_recovery(
            commit.evidence.clone(),
            Some(crate::memory::ingress_recovery::AtomicIngressMutation::Recovery(commit)),
            None,
        )
        .await
        .map(|(event, _)| event)
    }

    async fn commit_orphaned_ingress_recovery(
        &self,
        commit: crate::memory::ingress_recovery::IngressRecoveryCommit,
    ) -> anyhow::Result<MessageEvent> {
        ingress_recovery::validate_input_bounds(&commit.evidence)?;
        self.append_event_with_recovery(
            commit.evidence.clone(),
            Some(crate::memory::ingress_recovery::AtomicIngressMutation::Orphan(commit)),
            None,
        )
        .await
        .map(|(event, _)| event)
    }

    async fn commit_recovery_terminal(
        &self,
        commit: crate::memory::recovery_authority::RecoveryTerminalCommit,
        deadline: std::time::Instant,
    ) -> anyhow::Result<crate::memory::recovery_authority::RecoveryTerminalOutcome> {
        self.commit_recovery_terminal_impl(commit, deadline).await
    }

    async fn commit_owned_admission_failure(
        &self,
        event: MessageEventInput,
        ingress: crate::memory::ingress_recovery::IngressRecoveryCommit,
    ) -> anyhow::Result<MessageEvent> {
        self.commit_owned_admission_failure_impl(event, ingress).await
    }

    async fn append_message_event_until(
        &self,
        input: MessageEventInput,
        deadline: std::time::Instant,
    ) -> anyhow::Result<MessageEvent> {
        ingress_recovery::validate_input_bounds(&input)?;
        self.append_event_with_recovery(input, None, Some(deadline))
            .await
            .map(|(event, _)| event)
    }

    async fn project_console_message_until(
        &self,
        event: &MessageEvent,
        deadline: std::time::Instant,
    ) -> anyhow::Result<()> {
        self.project_console_message_with_deadline(event, Some(deadline)).await
    }

    async fn append_message_event(&self, input: MessageEventInput) -> anyhow::Result<MessageEvent> {
        self.append_event_with_recovery(input, None, None)
            .await
            .map(|(event, _)| event)
    }

    async fn append_message_events(&self, inputs: Vec<MessageEventInput>) -> Vec<anyhow::Result<MessageEvent>> {
        self.append_event_batch(inputs).await
    }

    async fn copy_events_for_branch(
        &self,
        plan: crate::memory::branch_copy::BranchCopyPlan,
    ) -> anyhow::Result<crate::memory::branch_copy::BranchCopyResult> {
        self.copy_branch_events(plan).await
    }

    async fn store_session_snapshot(&self, key: &str, content: &str, session_id: Option<&str>) -> anyhow::Result<()> {
        self.store_session_snapshot_impl(key, content, session_id, None).await
    }

    async fn store_session_snapshot_with_metadata(
        &self,
        key: &str,
        content: &str,
        session_id: Option<&str>,
        metadata: MemoryStoreMetadata,
    ) -> anyhow::Result<()> {
        self.store_session_snapshot_impl(key, content, session_id, Some(metadata))
            .await
    }

    async fn rewrite_tool_ledger_output(
        &self,
        workspace_id: &str,
        terminal_key: &str,
        effective_text: &str,
    ) -> anyhow::Result<bool> {
        self.rewrite_tool_ledger_output_impl(workspace_id, terminal_key, effective_text, None)
            .await
    }

    async fn delete_tool_output_document(&self, document_id: &str) -> anyhow::Result<bool> {
        self.delete_tool_output_document_impl(document_id).await
    }

    async fn replace_tool_ledger_payload(
        &self,
        workspace_id: &str,
        terminal_key: &str,
        payload: crate::memory::SealedLedgerPayload,
    ) -> anyhow::Result<bool> {
        self.rewrite_tool_ledger_output_impl(workspace_id, terminal_key, "", Some(payload.as_str()))
            .await
    }

    async fn find_message_event_by_idempotency_key(
        &self,
        workspace_id: &str,
        idempotency_key: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        self.find_message_event_by_idempotency_key_impl(workspace_id, idempotency_key)
            .await
    }

    async fn list_worker_launch_events(
        &self,
        workspace_id: &str,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.list_worker_launch_events_impl(workspace_id, after_id, limit).await
    }

    async fn list_owned_message_events_by_type(
        &self,
        workspace_id: &str,
        owner_id: &str,
        event_type: &str,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.list_owned_message_events_by_type_impl(workspace_id, owner_id, event_type, after_id, limit)
            .await
    }

    async fn find_owned_message_event_by_idempotency_key(
        &self,
        workspace_id: &str,
        owner_id: &str,
        idempotency_key: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        anyhow::ensure!(
            !workspace_id.is_empty() && !owner_id.is_empty() && !idempotency_key.is_empty(),
            "owned event lookup requires workspace, owner and key"
        );
        // The workspace/key index yields at most one row; filter owner before
        // returning any event content to the caller.
        Ok(self
            .find_message_event_by_idempotency_key(workspace_id, idempotency_key)
            .await?
            .filter(|event| event.owner_id.as_deref() == Some(owner_id)))
    }

    async fn turn_final_rows(
        &self,
        workspace_id: &str,
        owner_id: &str,
        run_ids: &[String],
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.turn_final_rows_impl(workspace_id, owner_id, run_ids).await
    }

    async fn find_owned_message_event(
        &self,
        workspace_id: &str,
        owner_id: &str,
        event_id: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        self.find_owned_message_event_impl(workspace_id, owner_id, event_id)
            .await
    }

    async fn list_message_events_since(
        &self,
        principal: &MemoryPrincipal,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.list_message_events_since_impl(principal, after_id, limit).await
    }

    async fn list_message_events_recent(
        &self,
        principal: &MemoryPrincipal,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.list_message_events_recent_impl(principal, limit).await
    }

    async fn list_message_events_time_range(
        &self,
        principal: &MemoryPrincipal,
        descendant_workspace_root: Option<&str>,
        start: &str,
        end: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.list_message_events_time_range_impl(principal, descendant_workspace_root, start, end, limit)
            .await
    }

    async fn load_recent_shared_context(&self, query: SharedContextQuery) -> anyhow::Result<Vec<MessageEvent>> {
        self.load_recent_shared_context_impl(query).await
    }

    async fn retrieve_decision_session(
        &self,
        principal: &MemoryPrincipal,
        before_event_id: &str,
        limit: u8,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Vec<crate::memory::traits::DecisionSessionHit>> {
        self.retrieve_decision_session_impl(principal, before_event_id, limit, deadline)
            .await
    }

    async fn load_recent_session_context(&self, query: SessionContextQuery) -> anyhow::Result<Vec<MessageEvent>> {
        self.load_recent_session_context_impl(query).await
    }

    async fn load_session_context_before(
        &self,
        query: SessionContextQuery,
        before_id: i64,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.load_session_context_before_impl(query, before_id).await
    }

    async fn newest_session_events_of_type(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        event_type: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.newest_session_events_of_type_impl(principal, session_key, event_type, limit)
            .await
    }

    async fn session_events_of_type_before(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        event_type: &str,
        before_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.session_events_of_type_before_impl(principal, session_key, event_type, before_id, limit)
            .await
    }

    async fn newest_owner_events_of_type(
        &self,
        principal: &MemoryPrincipal,
        event_type: &str,
        after_id: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.newest_owner_events_of_type_impl(principal, event_type, after_id, limit)
            .await
    }

    async fn search_transcripts(
        &self,
        principal: &MemoryPrincipal,
        query: &str,
        session_key: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<TranscriptHit>> {
        self.search_transcripts_impl(principal, query, session_key, limit).await
    }

    async fn excluded_transcript_rows(&self, row_ids: &[i64]) -> anyhow::Result<std::collections::HashSet<i64>> {
        self.excluded_transcript_rows_impl(row_ids).await
    }

    async fn message_event_ids_in_session(
        &self,
        principal: &MemoryPrincipal,
        event_ids: &[String],
    ) -> anyhow::Result<std::collections::HashSet<String>> {
        self.message_event_ids_in_session_impl(principal, event_ids).await
    }

    async fn warm_transcript_index(&self) -> anyhow::Result<()> {
        self.warm_transcript_index_impl().await
    }

    async fn append_memory_event(&self, mut input: MemoryEventInput) -> anyhow::Result<MemoryEvent> {
        // The event describing a run's memory write carries that run.
        if let Some(provenance) = self.write_provenance.as_deref()
            && input.run_id.is_none()
            && input.event_type == "memory.stored"
        {
            input.run_id = Some(provenance.run_id().to_owned());
            input.parent_run_id = provenance.parent_run_id().map(str::to_owned);
        }
        self.append_memory_event_impl(input).await
    }

    async fn list_memory_events_since(
        &self,
        principal: &MemoryPrincipal,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MemoryEvent>> {
        self.list_memory_events_since_impl(principal, after_id, limit).await
    }

    async fn list_memory_events_recent(
        &self,
        principal: &MemoryPrincipal,
        limit: usize,
    ) -> anyhow::Result<Vec<MemoryEvent>> {
        self.list_memory_events_recent_impl(principal, limit).await
    }

    async fn create_memory_draft(&self, input: MemoryDraftInput) -> anyhow::Result<MemoryDraft> {
        self.create_memory_draft_impl(input).await
    }

    async fn list_memory_drafts_for_run(
        &self,
        principal: &MemoryPrincipal,
        worker_run_id: &str,
    ) -> anyhow::Result<Vec<MemoryDraft>> {
        self.list_memory_drafts_for_run_impl(principal, worker_run_id).await
    }

    async fn merge_memory_draft(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
    ) -> anyhow::Result<Option<MemoryDraft>> {
        self.merge_memory_draft_impl(principal, draft_id).await
    }

    async fn reject_memory_draft(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
        reason: Option<&str>,
    ) -> anyhow::Result<Option<MemoryDraft>> {
        self.reject_memory_draft_impl(principal, draft_id, reason).await
    }

    async fn ingest_document(&self, input: DocumentIngestInput) -> anyhow::Result<DocumentRecord> {
        self.ingest_document_impl(input).await
    }

    async fn retrieve_decision_documents(
        &self,
        query: &str,
        limit: u8,
        principal: &MemoryPrincipal,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Vec<crate::memory::traits::DecisionDocumentHit>> {
        self.retrieve_decision_documents_impl(query, limit, principal, deadline)
            .await
    }

    async fn search_document_chunks(
        &self,
        principal: &MemoryPrincipal,
        query: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<DocumentSearchResult>> {
        self.search_document_chunks_impl(principal, query, limit).await
    }

    async fn get_document_chunk(&self, chunk_id: &str) -> anyhow::Result<Option<DocumentChunkRecord>> {
        self.get_document_chunk_impl(chunk_id).await
    }

    async fn get_document_chunk_scoped(
        &self,
        chunk_id: &str,
        principal: &MemoryPrincipal,
    ) -> anyhow::Result<Option<DocumentChunkRecord>> {
        self.get_document_chunk_scoped_impl(chunk_id, principal).await
    }

    async fn link_memory_source(&self, input: MemoryLinkInput) -> anyhow::Result<MemoryLink> {
        self.link_memory_source_impl(input).await
    }

    async fn append_retrieval_trace(&self, input: RetrievalTraceInput) -> anyhow::Result<RetrievalTrace> {
        self.append_retrieval_trace_impl(input).await
    }

    async fn append_compaction_run(&self, input: CompactionRunInput) -> anyhow::Result<CompactionRun> {
        self.append_compaction_run_impl(input).await
    }

    async fn health_check(&self) -> bool {
        let pool = self.pool.clone();
        crate::runtime::blocking::spawn_blocking(move || {
            // Probed on a reader: readers are opened lazily, so this is the
            // first place a database that read traffic can no longer open
            // becomes visible.
            pool.read()
                .and_then(|reader| reader.connection().map(|conn| conn.execute_batch("SELECT 1").is_ok()))
                .unwrap_or(false)
        })
        .await
        .unwrap_or(false)
    }

    async fn reindex(&self) -> anyhow::Result<usize> {
        Self::reindex(self).await
    }
}
