//! Postgres `Memory` method bodies: store group.
use crate::memory::postgres::rows::chat_profile_from_pg_row;
use crate::memory::postgres::{PG_DIALECT, PostgresMemory};
use crate::memory::{
    principal::{ChatType, MemoryWriteContext, classify_memory},
    traits::{ChatProfile, Memory, MemoryCategory, MemoryStoreMetadata, validate_memory_write_target},
};
use anyhow::Result;
use chrono::Utc;
use uuid::Uuid;

impl PostgresMemory {
    pub(super) async fn upsert_chat_profile_metadata_impl(
        &self,
        channel: &str,
        chat_id: &str,
        chat_kind: &str,
        title: Option<&str>,
    ) -> Result<()> {
        let client = self.client.clone();
        let table = self.qualified_chat_profiles_table();
        let channel = channel.to_string();
        let chat_id = chat_id.to_string();
        let chat_kind = chat_kind.to_string();
        let title = title.map(str::to_string);
        tokio::task::spawn_blocking(move || -> Result<()> {
            let now = Utc::now().to_rfc3339();
            let id = Uuid::new_v4().to_string();
            let stmt = format!(
                "INSERT INTO {table}
                    (id, channel, chat_id, chat_kind, title, purpose, notes, tags, updated_by, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, $5, NULL, NULL, '[]', 'auto', $6, $6)
                 ON CONFLICT (channel, chat_id) DO UPDATE SET
                    chat_kind = EXCLUDED.chat_kind,
                    title = CASE
                        WHEN EXCLUDED.title IS NOT NULL THEN EXCLUDED.title
                        ELSE {table}.title
                    END,
                    updated_at = EXCLUDED.updated_at"
            );
            client.with_client(|client| {
                client.execute(&stmt, &[&id, &channel, &chat_id, &chat_kind, &title, &now])?;
                Ok(())
            })
        })
        .await?
    }

    pub(super) async fn update_chat_profile_impl(
        &self,
        channel: &str,
        chat_id: &str,
        chat_kind: &str,
        purpose: Option<&str>,
        notes: Option<&str>,
        tags: Option<&[String]>,
        updated_by: &str,
    ) -> Result<ChatProfile> {
        let client = self.client.clone();
        let table = self.qualified_chat_profiles_table();
        let channel = channel.to_string();
        let chat_id = chat_id.to_string();
        let chat_kind = chat_kind.to_string();
        let purpose = purpose.map(str::to_string);
        let notes = notes.map(str::to_string);
        let tags_json = tags.map(serde_json::to_string).transpose()?;
        let updated_by = updated_by.to_string();
        tokio::task::spawn_blocking(move || -> Result<ChatProfile> {
            let now = Utc::now().to_rfc3339();
            let id = Uuid::new_v4().to_string();
            let stmt = format!(
                "INSERT INTO {table}
                    (id, channel, chat_id, chat_kind, title, purpose, notes, tags, updated_by, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, NULL, $5, $6, COALESCE($7, '[]'), $8, $9, $9)
                 ON CONFLICT (channel, chat_id) DO UPDATE SET
                    chat_kind = EXCLUDED.chat_kind,
                    purpose = COALESCE(EXCLUDED.purpose, {table}.purpose),
                    notes = COALESCE(EXCLUDED.notes, {table}.notes),
                    tags = COALESCE($7, {table}.tags),
                    updated_by = EXCLUDED.updated_by,
                    updated_at = EXCLUDED.updated_at
                 RETURNING id, channel, chat_id, chat_kind, title, purpose, notes, tags, updated_by, created_at, updated_at"
            );
            client.with_client(|client| {
                let row = client.query_one(
                    &stmt,
                    &[&id, &channel, &chat_id, &chat_kind, &purpose, &notes, &tags_json, &updated_by, &now],
                )?;
                Ok(chat_profile_from_pg_row(&row))
            })
        })
        .await?
    }

    pub(super) async fn get_chat_profile_impl(&self, channel: &str, chat_id: &str) -> Result<Option<ChatProfile>> {
        let client = self.client.clone();
        let table = self.qualified_chat_profiles_table();
        let channel = channel.to_string();
        let chat_id = chat_id.to_string();
        tokio::task::spawn_blocking(move || -> Result<Option<ChatProfile>> {
            let stmt = format!(
                "SELECT id, channel, chat_id, chat_kind, title, purpose, notes, tags, updated_by, created_at, updated_at
                 FROM {table}
                 WHERE channel = $1 AND chat_id = $2"
            );
            client.with_client(|client| {
                let row = client.query_opt(&stmt, &[&channel, &chat_id])?;
                Ok(row.as_ref().map(chat_profile_from_pg_row))
            })
        })
        .await?
    }

    pub(super) async fn store_impl(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
    ) -> Result<()> {
        self.store_with_metadata(key, content, category, session_id, MemoryStoreMetadata::default())
            .await
    }

    pub(super) async fn store_with_context_impl(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
        context: Option<&MemoryWriteContext>,
    ) -> Result<()> {
        self.store_with_context_and_metadata(
            key,
            content,
            category,
            session_id,
            context,
            MemoryStoreMetadata::default(),
        )
        .await
    }

    pub(super) async fn store_with_metadata_impl(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
        metadata: MemoryStoreMetadata,
    ) -> Result<()> {
        validate_memory_write_target(key, session_id)?;
        let (embedding, embedding_provider, embedding_model, embedding_dimensions, embedding_vector) = self
            .embedding_metadata_for_category(&category, content, None, None, true)
            .await?;
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let pgvector_available = self.pgvector_available;
        let key = key.to_string();
        let content = content.to_string();
        let category = Self::category_to_str(&category);
        let sid = session_id.map(str::to_string);

        tokio::task::spawn_blocking(move || -> Result<()> {
            let now = Utc::now();
            let stmt = format!(
                "
                INSERT INTO {qualified_table}
                    (
                        id, key, content, category, created_at, updated_at, session_id,
                        workspace_id, owner_id, agent_id, persona_id, source_event_id, source,
                        embedding, embedding_provider, embedding_model, embedding_dimensions
                    )
                VALUES
                    ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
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
                    source = EXCLUDED.source,
                    embedding = EXCLUDED.embedding,
                    embedding_provider = EXCLUDED.embedding_provider,
                    embedding_model = EXCLUDED.embedding_model,
                    embedding_dimensions = EXCLUDED.embedding_dimensions
                "
            );

            let id = Uuid::new_v4().to_string();
            client.with_client(|client| {
                client.execute(
                    &stmt,
                    &[
                        &id,
                        &key,
                        &content,
                        &category,
                        &now,
                        &now,
                        &sid,
                        &metadata.workspace_id,
                        &metadata.owner_id,
                        &metadata.agent_id,
                        &metadata.persona_id,
                        &metadata.source_event_id,
                        &metadata.source,
                        &embedding,
                        &embedding_provider,
                        &embedding_model,
                        &embedding_dimensions,
                    ],
                )?;
                if pgvector_available {
                    let update_vector_stmt =
                        format!("UPDATE {qualified_table} SET embedding_vector = $1::text::vector WHERE key = $2");
                    let clear_vector_stmt =
                        format!("UPDATE {qualified_table} SET embedding_vector = NULL WHERE key = $1");
                    if let Some(embedding_vector) = embedding_vector.as_ref() {
                        client.execute(&update_vector_stmt, &[embedding_vector, &key])?;
                    } else {
                        client.execute(&clear_vector_stmt, &[&key])?;
                    }
                }
                Ok(())
            })?;
            Ok(())
        })
        .await?
    }

    pub(super) async fn store_with_context_and_metadata_impl(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
        context: Option<&MemoryWriteContext>,
        metadata: MemoryStoreMetadata,
    ) -> Result<()> {
        let Some(context) = context.cloned() else {
            return self
                .store_with_metadata(key, content, category, session_id, metadata)
                .await;
        };

        validate_memory_write_target(key, session_id)?;
        // V02-R9: an owner-isolated write is confined to the caller's own keys,
        // exactly as on SQLite. A blank owner id refuses before any SQL runs,
        // and the isolated row is attributed to the authenticated owner alone.
        let isolated_owner = super::super::super::owner_predicate::isolated_store_owner(Some(&context))?;
        let mut metadata = metadata;
        if let Some(owner) = isolated_owner.as_ref() {
            metadata.owner_id = Some(owner.clone());
        }
        let isolation_workspace = metadata.workspace_id.clone().or_else(|| context.workspace_id.clone());
        let isolation_owner = metadata.owner_id.clone().or_else(|| {
            context.sender_id.clone().or_else(|| {
                context
                    .channel
                    .as_ref()
                    .zip(context.raw_sender.as_ref())
                    .map(|(channel, sender)| format!("anonymous:{channel}:{sender}"))
            })
        });
        let isolation_system = isolation_owner
            .as_deref()
            .is_some_and(super::super::super::principal::is_system_principal);
        let (embedding, embedding_provider, embedding_model, embedding_dimensions, embedding_vector) = self
            .embedding_metadata_for_category(
                &category,
                content,
                isolation_workspace.as_deref(),
                isolation_owner.as_deref(),
                isolation_system,
            )
            .await?;
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let pgvector_available = self.pgvector_available;
        let key = key.to_string();
        let content = content.to_string();
        let category = Self::category_to_str(&category);
        let sid = session_id.map(str::to_string);
        let rls_owner_isolated = isolated_owner.is_some();
        let owner_guard = super::super::super::owner_predicate::store_conflict_guard(
            PG_DIALECT,
            &qualified_table,
            isolated_owner.is_some(),
        );

        tokio::task::spawn_blocking(move || -> Result<()> {
            let now = Utc::now();
            let principal = Self::principal_from_context(&context);
            let classified = classify_memory(&context, &content, &principal);
            let risk_json = serde_json::to_string(&classified.risk_signals)?;
            let chat_type = context
                .chat_type
                .as_deref()
                .map(ChatType::from_str)
                .map(|chat_type| chat_type.as_str().to_string());
            let sender_id = context.sender_id.clone().or_else(|| {
                if context.channel.is_some() && context.raw_sender.is_some() {
                    Some(principal.user_id.clone())
                } else {
                    None
                }
            });
            let owner_id = metadata.owner_id.clone().or_else(|| sender_id.clone());
            let workspace_id = metadata.workspace_id.clone().or_else(|| context.workspace_id.clone());
            let rls_system = super::super::super::principal::is_system_principal(&principal.user_id);
            // FIX-P0-23 (#4 F4): persist topic_id instead of hard-coded NULL.
            // Prefer the explicit metadata topic_id; fall back to source_event_id
            // (source_event_id as the fallback) so a write still threads back to its
            // originating event for Project-visibility scope resolution.
            let topic_id = metadata.topic_id.clone().or_else(|| metadata.source_event_id.clone());
            let stmt = format!(
                "
                INSERT INTO {qualified_table}
                    (
                        id, key, content, category, created_at, updated_at, session_id,
                        workspace_id, owner_id, agent_id, persona_id, source_event_id, source,
                        embedding, embedding_provider, embedding_model, embedding_dimensions,
                        channel, chat_type, chat_id, sender_id, raw_sender, topic_id,
                        visibility, sensitivity, risk_signals, policy_version
                    )
                VALUES
                    ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                     $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27)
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
                    source = EXCLUDED.source,
                    embedding = EXCLUDED.embedding,
                    embedding_provider = EXCLUDED.embedding_provider,
                    embedding_model = EXCLUDED.embedding_model,
                    embedding_dimensions = EXCLUDED.embedding_dimensions,
                    channel = EXCLUDED.channel,
                    chat_type = EXCLUDED.chat_type,
                    chat_id = EXCLUDED.chat_id,
                    sender_id = EXCLUDED.sender_id,
                    raw_sender = EXCLUDED.raw_sender,
                    topic_id = EXCLUDED.topic_id,
                    visibility = EXCLUDED.visibility,
                    sensitivity = EXCLUDED.sensitivity,
                    risk_signals = EXCLUDED.risk_signals,
                    policy_version = EXCLUDED.policy_version{owner_guard}
                "
            );

            let id = Uuid::new_v4().to_string();
            let refused = || -> anyhow::Error {
                super::super::super::owner_predicate::OwnerScopedStoreRefusal::KeyNotAvailable { key: key.clone() }
                    .into()
            };
            client.with_client(|client| {
                let mut tx = client.transaction()?;
                Self::apply_rls_context_raw(
                    &mut tx,
                    rls_system,
                    workspace_id.as_deref(),
                    owner_id.as_deref(),
                    rls_owner_isolated,
                )?;
                let written = tx.execute(
                    &stmt,
                    &[
                        &id,
                        &key,
                        &content,
                        &category,
                        &now,
                        &now,
                        &sid,
                        &workspace_id,
                        &owner_id,
                        &metadata.agent_id,
                        &metadata.persona_id,
                        &metadata.source_event_id,
                        &metadata.source,
                        &embedding,
                        &embedding_provider,
                        &embedding_model,
                        &embedding_dimensions,
                        &context.channel,
                        &chat_type,
                        &context.chat_id,
                        &sender_id,
                        &context.raw_sender,
                        &topic_id,
                        &classified.visibility.as_str(),
                        &classified.sensitivity.as_str(),
                        &risk_json,
                        &classified.policy_version,
                    ],
                );
                // An isolated write that meets another owner's key ends in one
                // of two ways, and both are the same refusal: the conflict
                // guard suppresses the update (zero rows), or the
                // `memories_owner_isolation` policy rejects the existing row
                // outright (`42501`) — which of the two PostgreSQL reports for
                // a non-shared row is pinned by
                // `postgres_owner_isolated_store_refuses_a_cross_owner_upsert`.
                let written = match written {
                    Ok(rows) => rows,
                    Err(error)
                        if isolated_owner.is_some()
                            && error.code() == Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE) =>
                    {
                        return Err(refused());
                    }
                    Err(error) => return Err(error.into()),
                };
                if isolated_owner.is_some() && written == 0 {
                    return Err(refused());
                }
                if pgvector_available {
                    let update_vector_stmt = format!(
                        "UPDATE {qualified_table} SET embedding_vector = $1::text::vector \
                         WHERE key = $2 AND workspace_id = $3 AND owner_id = $4"
                    );
                    let clear_vector_stmt = format!(
                        "UPDATE {qualified_table} SET embedding_vector = NULL \
                         WHERE key = $1 AND workspace_id = $2 AND owner_id = $3"
                    );
                    if let Some(embedding_vector) = embedding_vector.as_ref() {
                        tx.execute(&update_vector_stmt, &[embedding_vector, &key, &workspace_id, &owner_id])?;
                    } else {
                        tx.execute(&clear_vector_stmt, &[&key, &workspace_id, &owner_id])?;
                    }
                }
                tx.commit()?;
                Ok(())
            })?;
            Ok(())
        })
        .await?
    }
}
