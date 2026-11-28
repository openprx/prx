//! Postgres `Memory` method bodies: sessions group.
use crate::memory::postgres::PostgresMemory;
use crate::memory::traits::{ConversationTurn, MemoryPrincipal, MessageEvent};
use anyhow::Result;
use chrono::Utc;

impl PostgresMemory {
    #[allow(clippy::too_many_arguments)]

    pub(super) async fn create_conversation_session_impl(&self, session_key: &str, owner_id: &str) -> Result<()> {
        anyhow::ensure!(
            !session_key.is_empty() && !owner_id.is_empty(),
            "session identity is empty"
        );
        let client = self.client.clone();
        let table = self.qualified_sessions_table();
        let session_key = session_key.to_owned();
        let owner_id = owner_id.to_owned();
        tokio::task::spawn_blocking(move || -> Result<()> {
            client.with_client(|client| {
                let now = Utc::now().to_rfc3339();
                client.execute(&format!("INSERT INTO {table}
                    (session_key, channel, sender, owner_id, created_at, updated_at, message_count, last_message_preview)
                    VALUES ($1, 'console', $2, $2, $3, $3, 0, '')"), &[&session_key, &owner_id, &now])?;
                Ok(())
            })
        }).await?
    }

    pub(super) async fn append_conversation_turn_impl(
        &self,
        session_key: &str,
        channel: &str,
        sender: &str,
        role: &str,
        content: &str,
        timestamp: Option<&str>,
        message_id: Option<&str>,
        owner_id: Option<&str>,
        _agent_partition: Option<&crate::memory::AgentPartition>,
    ) -> Result<()> {
        let client = self.client.clone();
        let sessions_table = self.qualified_sessions_table();
        let turns_table = self.qualified_conversation_turns_table();
        let session_key = session_key.to_string();
        let channel = channel.to_string();
        let sender = sender.to_string();
        let role = role.to_string();
        let content = content.to_string();
        let timestamp = timestamp.map(str::to_string).unwrap_or_else(|| Utc::now().to_rfc3339());
        let message_id = message_id.map(str::to_string);
        let owner_id = owner_id
            .map(str::to_string)
            .or_else(|| Some(format!("legacy:{session_key}")));
        let preview: String = content.chars().take(200).collect();

        tokio::task::spawn_blocking(move || -> Result<()> {
            client.with_client(|client| {
                let mut tx = client.transaction()?;
                let session_sql = format!(
                    "INSERT INTO {sessions_table} (
                         session_key, channel, sender, owner_id,
                         created_at, updated_at, message_count, last_message_preview
                     ) VALUES ($1, $2, $3, $4, $5, $5, 1, $6)
                     ON CONFLICT (session_key) DO UPDATE SET
                         channel = EXCLUDED.channel,
                         sender = EXCLUDED.sender,
                         owner_id = COALESCE(EXCLUDED.owner_id, {sessions_table}.owner_id),
                         updated_at = EXCLUDED.updated_at,
                         message_count = {sessions_table}.message_count + 1,
                         last_message_preview = EXCLUDED.last_message_preview"
                );
                tx.execute(
                    &session_sql,
                    &[&session_key, &channel, &sender, &owner_id, &timestamp, &preview],
                )?;

                let turn_sql = format!(
                    "INSERT INTO {turns_table} (session_key, owner_id, role, content, timestamp, message_id)
                     VALUES ($1, $2, $3, $4, $5, $6)"
                );
                tx.execute(
                    &turn_sql,
                    &[&session_key, &owner_id, &role, &content, &timestamp, &message_id],
                )?;
                tx.commit()?;
                Ok(())
            })
        })
        .await?
    }

    pub(super) async fn project_console_message_impl(&self, event: &MessageEvent) -> Result<()> {
        event.validate_console_projection()?;
        let event = event.clone();
        let client = self.client.clone();
        let events_table = self.qualified_message_events_table.clone();
        let sessions_table = self.qualified_sessions_table();
        let turns_table = self.qualified_conversation_turns_table();
        tokio::task::spawn_blocking(move || -> Result<()> {
            client.with_client(|client| {
                let mut tx = client.transaction()?;
                // The event row lock serializes competing retries of this exact
                // projection across backend instances, before checking history.
                let row = tx.query_one(&format!(
                    "SELECT id, event_id, idempotency_key, workspace_id, owner_id, source, channel, session_key,
                            parent_session_key, run_id, parent_run_id, agent_id, persona_id,
                            sender, recipient, role, event_type, source_ref_json, subject_ref_json,
                            goal_id, causation_event_id, correlation_id, attempt_id, lease_epoch, config_generation_id, config_source_revision,
                            content, content_hash, raw_payload_json, visibility, created_at, updated_at
                     FROM {events_table} WHERE event_id = $1 AND workspace_id = $2 AND owner_id = $3 FOR UPDATE"),
                    &[&event.event_id, &event.workspace_id, &event.owner_id])?;
                let durable = Self::row_to_message_event(&row)?;
                anyhow::ensure!(serde_json::to_value(&durable)? == serde_json::to_value(&event)?,
                    "console projection differs from its durable event");
                let existing = tx.query(&format!("SELECT session_key, owner_id, role, content FROM {turns_table}
                    WHERE message_event_id = $1 OR message_id = $1 LIMIT 2"), &[&event.event_id])?;
                if let Some(row) = existing.first() {
                    anyhow::ensure!(existing.len() == 1
                        && Some(row.get::<_, String>(0)) == event.session_key
                        && row.get::<_, Option<String>>(1) == event.owner_id
                        && row.get::<_, String>(2) == event.role && row.get::<_, String>(3) == event.content,
                        "console message projection conflicts with its durable event");
                    return Ok(());
                }
                let preview: String = event.content.chars().take(200).collect();
                tx.execute(&format!("INSERT INTO {sessions_table} AS current_session
                    (session_key, channel, sender, owner_id, created_at, updated_at, message_count, last_message_preview)
                    VALUES ($1, $2, $3, $4, $5, $5, 1, $6)
                    ON CONFLICT(session_key) DO UPDATE SET
                        message_count = COALESCE(current_session.message_count, 0) + 1,
                        channel = CASE WHEN EXCLUDED.updated_at >= current_session.updated_at THEN EXCLUDED.channel ELSE current_session.channel END,
                        sender = CASE WHEN EXCLUDED.updated_at >= current_session.updated_at THEN EXCLUDED.sender ELSE current_session.sender END,
                        owner_id = CASE WHEN EXCLUDED.updated_at >= current_session.updated_at THEN EXCLUDED.owner_id ELSE current_session.owner_id END,
                        last_message_preview = CASE WHEN EXCLUDED.updated_at >= current_session.updated_at THEN EXCLUDED.last_message_preview ELSE current_session.last_message_preview END,
                        updated_at = GREATEST(current_session.updated_at, EXCLUDED.updated_at)"),
                    &[&event.session_key, &event.channel, &event.sender, &event.owner_id, &event.created_at, &preview])?;
                tx.execute(&format!("INSERT INTO {turns_table}
                    (session_key, owner_id, role, content, timestamp, message_id, message_event_id, agent_id, persona_id, visibility)
                    VALUES ($1, $2, $3, $4, $5, $6, $6, $7, $8, 'session')"),
                    &[&event.session_key, &event.owner_id, &event.role, &event.content, &event.created_at,
                        &event.event_id, &event.agent_id, &event.persona_id])?;
                tx.commit()?;
                Ok(())
            })
        }).await?
    }

    pub(super) async fn list_console_terminal_events_impl(
        &self,
        workspace_id: &str,
        session_key: &str,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<MessageEvent>> {
        anyhow::ensure!(
            !workspace_id.is_empty() && !session_key.is_empty(),
            "console recovery scope is empty"
        );
        let workspace_id = workspace_id.to_owned();
        let session_key = session_key.to_owned();
        let limit = i64::try_from(limit.clamp(1, 128))?;
        let client = self.client.clone();
        let table = self.qualified_message_events_table.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<MessageEvent>> {
            client.with_client(|client| {
                let rows = client.query(&format!("SELECT id, event_id, idempotency_key, workspace_id, owner_id, source, channel, session_key,
                        parent_session_key, run_id, parent_run_id, agent_id, persona_id,
                        sender, recipient, role, event_type, source_ref_json, subject_ref_json,
                        goal_id, causation_event_id, correlation_id, attempt_id, lease_epoch, config_generation_id, config_source_revision,
                        content, content_hash, raw_payload_json, visibility, created_at, updated_at
                    FROM {table} WHERE workspace_id = $1 AND session_key = $2
                    AND source = 'console' AND event_type = 'turn.finalized' AND id > $3
                    ORDER BY id ASC LIMIT $4"), &[&workspace_id, &session_key, &after_id, &limit])?;
                rows.iter().map(Self::row_to_message_event).collect()
            })
        }).await?
    }

    pub(super) async fn list_conversation_turns_impl(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ConversationTurn>> {
        self.list_conversation_turns_ordered(principal, session_key, limit, offset, false)
            .await
    }

    pub(super) async fn list_console_conversation_turns_impl(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ConversationTurn>> {
        principal.reject_named_scope()?;
        self.list_conversation_turns_ordered(principal, session_key, limit, offset, true)
            .await
    }

    pub(super) async fn load_recent_conversation_histories_impl(
        &self,
        principal: &MemoryPrincipal,
        max_turns_per_session: usize,
        max_sessions: usize,
    ) -> Result<std::collections::HashMap<String, Vec<ConversationTurn>>> {
        let client = self.client.clone();
        let sessions_table = self.qualified_sessions_table();
        let turns_table = self.qualified_conversation_turns_table();
        let owner_id = principal
            .owner_id
            .as_deref()
            .filter(|owner| !owner.trim().is_empty())
            .map(str::to_string);
        #[allow(clippy::cast_possible_wrap)]
        let max_turns = max_turns_per_session.clamp(1, 500) as i64;
        #[allow(clippy::cast_possible_wrap)]
        let max_sessions = max_sessions.clamp(1, 500) as i64;
        let system_allowed = Self::is_system_principal(principal);

        tokio::task::spawn_blocking(
            move || -> Result<std::collections::HashMap<String, Vec<ConversationTurn>>> {
                let stmt = format!(
                    "SELECT id, session_key, role, content, timestamp, message_id
                     FROM (
                         SELECT
                             ct.id, ct.session_key, ct.role, ct.content, ct.timestamp, ct.message_id,
                             ROW_NUMBER() OVER (PARTITION BY ct.session_key ORDER BY ct.id DESC) AS row_num
                         FROM {turns_table} ct
                         INNER JOIN (
                             SELECT session_key
                             FROM {sessions_table}
                             WHERE $3
                                OR owner_id = $4
                                OR owner_id IS NULL
                                OR owner_id = 'legacy:' || session_key
                             ORDER BY updated_at DESC
                             LIMIT $2
                         ) recent_sessions
                         ON recent_sessions.session_key = ct.session_key
                         WHERE $3
                            OR ct.owner_id = $4
                            OR ct.owner_id IS NULL
                            OR ct.owner_id = 'legacy:' || ct.session_key
                     ) sub
                     WHERE row_num <= $1
                     ORDER BY session_key ASC, id ASC"
                );
                let rows = client.with_client(|client| {
                    Ok(client.query(&stmt, &[&max_turns, &max_sessions, &system_allowed, &owner_id])?)
                })?;
                let mut histories: std::collections::HashMap<String, Vec<ConversationTurn>> =
                    std::collections::HashMap::new();
                for row in &rows {
                    let turn = ConversationTurn {
                        id: row.get(0),
                        session_key: row.get(1),
                        role: row.get(2),
                        content: row.get(3),
                        timestamp: row.get(4),
                        message_id: row.get(5),
                        message_event_id: None,
                    };
                    histories.entry(turn.session_key.clone()).or_default().push(turn);
                }
                Ok(histories)
            },
        )
        .await?
    }
}
