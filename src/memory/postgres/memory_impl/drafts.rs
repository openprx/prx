//! Postgres `Memory` method bodies: drafts group.
use crate::memory::postgres::PostgresMemory;
use crate::memory::traits::{MemoryDraft, MemoryDraftInput, MemoryPrincipal};
use anyhow::Result;
use chrono::Utc;
use uuid::Uuid;

impl PostgresMemory {
    pub(super) async fn create_memory_draft_impl(&self, input: MemoryDraftInput) -> Result<MemoryDraft> {
        let client = self.client.clone();
        let qualified_drafts_table = self.qualified_drafts_table.clone();
        let qualified_memory_events_table = self.qualified_memory_events_table.clone();
        let draft_id = input.draft_id.unwrap_or_else(|| Uuid::new_v4().to_string());
        let category = Self::category_to_str(&input.category);
        let visibility = input.visibility.as_str().to_string();

        tokio::task::spawn_blocking(move || -> Result<MemoryDraft> {
            let now = Utc::now();
            let stmt = format!(
                "
                INSERT INTO {qualified_drafts_table}
                    (
                        draft_id, workspace_id, owner_id, worker_run_id, parent_run_id, session_key,
                        agent_id, persona_id, key, content, category, source_event_id,
                        visibility, status, payload_json, created_at, updated_at
                    )
                VALUES
                    ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, 'pending', $14, $15, $16)
                ON CONFLICT (draft_id) DO UPDATE SET
                    workspace_id = EXCLUDED.workspace_id,
                    owner_id = EXCLUDED.owner_id,
                    worker_run_id = EXCLUDED.worker_run_id,
                    parent_run_id = EXCLUDED.parent_run_id,
                    session_key = EXCLUDED.session_key,
                    agent_id = EXCLUDED.agent_id,
                    persona_id = EXCLUDED.persona_id,
                    key = EXCLUDED.key,
                    content = EXCLUDED.content,
                    category = EXCLUDED.category,
                    source_event_id = EXCLUDED.source_event_id,
                    visibility = EXCLUDED.visibility,
                    payload_json = EXCLUDED.payload_json,
                    updated_at = EXCLUDED.updated_at
                RETURNING
                    id, draft_id, workspace_id, owner_id, worker_run_id, parent_run_id, session_key,
                    agent_id, persona_id, key, content, category, source_event_id,
                    visibility, status, payload_json, created_at, updated_at
                "
            );
            let outbox_stmt = format!(
                // C03: the draft's own owner is recorded in the column, not only
                // inside `payload_json`, so a `session`/`private` row born here
                // is attributed and stays readable by its owner-isolated owner.
                "
                INSERT INTO {qualified_memory_events_table} (
                    event_id, workspace_id, owner_id, event_type, subject_table, subject_id, session_key,
                    agent_id, persona_id, visibility, payload_json, created_at
                )
                VALUES ($1, $2, $3, 'memory.draft.created', 'memory_drafts', $4, $5, $6, $7, $8, $9, $10)
                "
            );
            let row = client.with_client(|client| {
                let mut tx = client.transaction()?;
                let row = tx.query_one(
                    &stmt,
                    &[
                        &draft_id,
                        &input.workspace_id,
                        &input.owner_id,
                        &input.worker_run_id,
                        &input.parent_run_id,
                        &input.session_key,
                        &input.agent_id,
                        &input.persona_id,
                        &input.key,
                        &input.content,
                        &category,
                        &input.source_event_id,
                        &visibility,
                        &input.payload_json,
                        &now,
                        &now,
                    ],
                )?;
                let draft = Self::row_to_draft(&row)?;
                let payload_json = serde_json::json!({
                    "worker_run_id": draft.worker_run_id,
                    "owner_id": draft.owner_id,
                    "parent_run_id": draft.parent_run_id,
                    "key": draft.key,
                })
                .to_string();
                tx.execute(
                    &outbox_stmt,
                    &[
                        &Uuid::new_v4().to_string(),
                        &draft.workspace_id,
                        &draft.owner_id,
                        &draft.draft_id,
                        &draft.session_key,
                        &draft.agent_id,
                        &draft.persona_id,
                        &draft.visibility.as_str(),
                        &payload_json,
                        &Utc::now(),
                    ],
                )?;
                tx.commit()?;
                Ok(row)
            })?;
            Self::row_to_draft(&row)
        })
        .await?
    }

    pub(super) async fn list_memory_drafts_for_run_impl(
        &self,
        principal: &MemoryPrincipal,
        worker_run_id: &str,
    ) -> Result<Vec<MemoryDraft>> {
        let client = self.client.clone();
        let qualified_drafts_table = self.qualified_drafts_table.clone();
        let worker_run_id = worker_run_id.to_string();
        // Owner ACL: only return drafts owned by the principal (or ownerless /
        // system-created drafts). System principals bypass the filter.
        let owner = if Self::is_system_principal(principal) {
            None
        } else {
            principal
                .owner_id
                .as_deref()
                .filter(|owner| !owner.trim().is_empty())
                .map(str::to_string)
        };

        tokio::task::spawn_blocking(move || -> Result<Vec<MemoryDraft>> {
            let owner_clause = if owner.is_some() {
                "AND (owner_id = $2 OR owner_id IS NULL)"
            } else {
                ""
            };
            let stmt = format!(
                "
                SELECT
                    id, draft_id, workspace_id, owner_id, worker_run_id, parent_run_id, session_key,
                    agent_id, persona_id, key, content, category, source_event_id,
                    visibility, status, payload_json, created_at, updated_at
                FROM {qualified_drafts_table}
                WHERE worker_run_id = $1 {owner_clause}
                ORDER BY id
                "
            );
            let rows = client.with_client(|client| {
                if let Some(owner) = owner.as_deref() {
                    Ok(client.query(&stmt, &[&worker_run_id, &owner])?)
                } else {
                    Ok(client.query(&stmt, &[&worker_run_id])?)
                }
            })?;
            rows.iter()
                .map(Self::row_to_draft)
                .collect::<Result<Vec<MemoryDraft>>>()
        })
        .await?
    }

    pub(super) async fn merge_memory_draft_impl(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
    ) -> Result<Option<MemoryDraft>> {
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let qualified_drafts_table = self.qualified_drafts_table.clone();
        let qualified_memory_events_table = self.qualified_memory_events_table.clone();
        let draft_id = draft_id.to_string();
        let owner = if Self::is_system_principal(principal) {
            None
        } else {
            principal
                .owner_id
                .as_deref()
                .filter(|owner| !owner.trim().is_empty())
                .map(str::to_string)
        };

        tokio::task::spawn_blocking(move || -> Result<Option<MemoryDraft>> {
            let select_stmt = format!(
                "
                SELECT
                    id, draft_id, workspace_id, owner_id, worker_run_id, parent_run_id, session_key,
                    agent_id, persona_id, key, content, category, source_event_id,
                    visibility, status, payload_json, created_at, updated_at
                FROM {qualified_drafts_table}
                WHERE draft_id = $1
                LIMIT 1
                "
            );
            let Some(row) = client.with_client(|client| Ok(client.query_opt(&select_stmt, &[&draft_id])?))? else {
                return Ok(None);
            };
            let draft = Self::row_to_draft(&row)?;
            // Owner ACL: reject merge attempts on drafts owned by a different principal.
            if let Some(owner) = owner.as_deref() {
                if let Some(draft_owner) = draft.owner_id.as_deref() {
                    if draft_owner != owner {
                        anyhow::bail!("memory draft {} is owned by a different principal", draft.draft_id);
                    }
                }
            }
            if draft.status != "pending" && draft.status != "merge_requested" {
                return Ok(Some(draft));
            }

            let category = Self::category_to_str(&draft.category);
            let now = Utc::now();
            let memory_id = Uuid::new_v4().to_string();
            let upsert_stmt = format!(
                "
                INSERT INTO {qualified_table}
                    (
                        id, key, content, category, created_at, updated_at, session_id,
                        workspace_id, owner_id, agent_id, persona_id, source_event_id, source
                    )
                VALUES
                    ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 'memory_draft')
                ON CONFLICT (key) DO UPDATE SET
                    content = EXCLUDED.content,
                    category = EXCLUDED.category,
                    updated_at = EXCLUDED.updated_at,
                    session_id = EXCLUDED.session_id,
                    workspace_id = EXCLUDED.workspace_id,
                    owner_id = EXCLUDED.owner_id,
                    agent_id = EXCLUDED.agent_id,
                    persona_id = EXCLUDED.persona_id,
                    source_event_id = EXCLUDED.source_event_id,
                    source = EXCLUDED.source
                "
            );
            let update_stmt = format!(
                "
                UPDATE {qualified_drafts_table}
                SET status = 'merged', updated_at = $2
                WHERE draft_id = $1
                RETURNING
                    id, draft_id, workspace_id, owner_id, worker_run_id, parent_run_id, session_key,
                    agent_id, persona_id, key, content, category, source_event_id,
                    visibility, status, payload_json, created_at, updated_at
                "
            );
            let outbox_stmt = format!(
                // C03: see `create_memory_draft` - the owner goes in the column.
                "
                INSERT INTO {qualified_memory_events_table} (
                    event_id, workspace_id, owner_id, event_type, subject_table, subject_id, session_key,
                    agent_id, persona_id, visibility, payload_json, created_at
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
                "
            );
            let row = client.with_client(|client| {
                let mut tx = client.transaction()?;
                tx.execute(
                    &upsert_stmt,
                    &[
                        &memory_id,
                        &draft.key,
                        &draft.content,
                        &category,
                        &now,
                        &now,
                        &draft.session_key,
                        &draft.workspace_id,
                        &draft.owner_id,
                        &draft.agent_id,
                        &draft.persona_id,
                        &draft.source_event_id,
                    ],
                )?;
                let row = tx.query_one(&update_stmt, &[&draft_id, &now])?;
                let merged = Self::row_to_draft(&row)?;
                let payload_json = serde_json::json!({
                    "draft_id": merged.draft_id,
                    "owner_id": merged.owner_id,
                    "worker_run_id": merged.worker_run_id,
                    "parent_run_id": merged.parent_run_id,
                    "key": merged.key,
                })
                .to_string();
                for (event_type, subject_table, subject_id) in [
                    ("memory.draft.merged", "memory_drafts", merged.draft_id.as_str()),
                    ("memory.stored", "memories", merged.key.as_str()),
                ] {
                    tx.execute(
                        &outbox_stmt,
                        &[
                            &Uuid::new_v4().to_string(),
                            &merged.workspace_id,
                            &merged.owner_id,
                            &event_type,
                            &subject_table,
                            &subject_id,
                            &merged.session_key,
                            &merged.agent_id,
                            &merged.persona_id,
                            &merged.visibility.as_str(),
                            &payload_json,
                            &Utc::now(),
                        ],
                    )?;
                }
                tx.commit()?;
                Ok(row)
            })?;
            Ok(Some(Self::row_to_draft(&row)?))
        })
        .await?
    }

    pub(super) async fn reject_memory_draft_impl(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
        reason: Option<&str>,
    ) -> Result<Option<MemoryDraft>> {
        let client = self.client.clone();
        let qualified_drafts_table = self.qualified_drafts_table.clone();
        let qualified_memory_events_table = self.qualified_memory_events_table.clone();
        let draft_id = draft_id.to_string();
        let reason = reason.map(str::to_string);
        let owner = if Self::is_system_principal(principal) {
            None
        } else {
            principal
                .owner_id
                .as_deref()
                .filter(|owner| !owner.trim().is_empty())
                .map(str::to_string)
        };

        tokio::task::spawn_blocking(move || -> Result<Option<MemoryDraft>> {
            let now = Utc::now();
            // Owner ACL: reject attempts on drafts owned by a different principal.
            if let Some(owner) = owner.as_deref() {
                let select_owner = format!("SELECT owner_id FROM {qualified_drafts_table} WHERE draft_id = $1 LIMIT 1");
                let existing = client.with_client(|client| Ok(client.query_opt(&select_owner, &[&draft_id])?))?;
                if let Some(row) = existing {
                    let draft_owner: Option<String> = row.get(0);
                    if let Some(draft_owner) = draft_owner {
                        if draft_owner != owner {
                            anyhow::bail!("memory draft {draft_id} is owned by a different principal");
                        }
                    }
                }
            }
            let payload = reason
                .as_ref()
                .map(|reason| serde_json::json!({ "reason": reason }).to_string());
            let stmt = format!(
                "
                UPDATE {qualified_drafts_table}
                SET
                    status = 'rejected',
                    payload_json = COALESCE($3, payload_json),
                    updated_at = $2
                WHERE draft_id = $1
                RETURNING
                    id, draft_id, workspace_id, owner_id, worker_run_id, parent_run_id, session_key,
                    agent_id, persona_id, key, content, category, source_event_id,
                    visibility, status, payload_json, created_at, updated_at
                "
            );
            let outbox_stmt = format!(
                // C03: see `create_memory_draft` - the owner goes in the column.
                "
                INSERT INTO {qualified_memory_events_table} (
                    event_id, workspace_id, owner_id, event_type, subject_table, subject_id, session_key,
                    agent_id, persona_id, visibility, payload_json, created_at
                )
                VALUES ($1, $2, $3, 'memory.draft.rejected', 'memory_drafts', $4, $5, $6, $7, $8, $9, $10)
                "
            );
            let row = client.with_client(|client| {
                let mut tx = client.transaction()?;
                let row = tx.query_opt(&stmt, &[&draft_id, &now, &payload])?;
                if let Some(row) = &row {
                    let draft = Self::row_to_draft(row)?;
                    let payload_json = serde_json::json!({
                        "draft_id": draft.draft_id,
                        "owner_id": draft.owner_id,
                        "worker_run_id": draft.worker_run_id,
                        "parent_run_id": draft.parent_run_id,
                        "key": draft.key,
                        "reason": reason.as_deref(),
                    })
                    .to_string();
                    tx.execute(
                        &outbox_stmt,
                        &[
                            &Uuid::new_v4().to_string(),
                            &draft.workspace_id,
                            &draft.owner_id,
                            &draft.draft_id,
                            &draft.session_key,
                            &draft.agent_id,
                            &draft.persona_id,
                            &draft.visibility.as_str(),
                            &payload_json,
                            &Utc::now(),
                        ],
                    )?;
                }
                tx.commit()?;
                Ok(row)
            })?;
            row.as_ref().map(Self::row_to_draft).transpose()
        })
        .await?
    }

    pub(super) async fn increment_useful_count_impl(&self, id: &str) -> Result<()> {
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let id = id.to_string();

        // Same scope as `forget` and `count`, which also take no caller
        // context: the pooled connection is the trusted system session. As in
        // SQLite, an unknown id updates nothing and is not an error.
        tokio::task::spawn_blocking(move || -> Result<()> {
            let stmt = format!(
                "UPDATE {qualified_table}
                 SET useful_count = COALESCE(useful_count, 0) + 1,
                     updated_at = $1
                 WHERE id = $2"
            );
            let now = Utc::now();
            client.with_client(|client| Ok(client.execute(&stmt, &[&now, &id])?))?;
            Ok(())
        })
        .await?
    }
}
