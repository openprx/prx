//! Postgres `Memory` method bodies: events group.
use crate::memory::postgres::{PG_DIALECT, PostgresMemory};
use crate::memory::traits::{
    Memory, MemoryEvent, MemoryEventInput, MemoryPrincipal, MessageEvent, SessionContextQuery, SharedContextQuery,
};
use anyhow::Result;
use chrono::Utc;
use uuid::Uuid;

impl PostgresMemory {
    pub(super) async fn find_message_event_by_idempotency_key_impl(
        &self,
        workspace_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<MessageEvent>> {
        let client = self.client.clone();
        let qualified_message_events_table = self.qualified_message_events_table.clone();
        let workspace_id = workspace_id.to_string();
        let idempotency_key = idempotency_key.to_string();
        tokio::task::spawn_blocking(move || {
            client.with_client(|client| {
                let stmt = format!(
                    "SELECT id, event_id, idempotency_key, workspace_id, owner_id, source, channel, session_key,
                            parent_session_key, run_id, parent_run_id, agent_id, persona_id,
                            sender, recipient, role, event_type, source_ref_json, subject_ref_json,
                            goal_id, causation_event_id, correlation_id, attempt_id, lease_epoch, config_generation_id, config_source_revision,
                            content, content_hash, raw_payload_json, visibility, created_at, updated_at
                     FROM {qualified_message_events_table}
                     WHERE workspace_id = $1 AND idempotency_key = $2
                     LIMIT 1"
                );
                client
                    .query_opt(&stmt, &[&workspace_id, &idempotency_key])?
                    .map(|row| Self::row_to_message_event(&row))
                    .transpose()
            })
        })
        .await?
    }

    pub(super) async fn list_worker_launch_events_impl(
        &self,
        workspace_id: &str,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        anyhow::ensure!(
            !workspace_id.is_empty() && after_id >= 0 && (1..=128).contains(&limit),
            "worker launch discovery requires workspace, nonnegative cursor and limit 1..=128"
        );
        let workspace_id = workspace_id.to_owned();
        let limit = i64::try_from(limit)?;
        let client = self.client.clone();
        let table = self.qualified_message_events_table.clone();
        tokio::task::spawn_blocking(move || {
            client.with_client(|client| {
                let query = format!(
                    "SELECT id, event_id, idempotency_key, workspace_id, owner_id, source, channel, session_key,
                        parent_session_key, run_id, parent_run_id, agent_id, persona_id,
                        sender, recipient, role, event_type, source_ref_json, subject_ref_json,
                        goal_id, causation_event_id, correlation_id, attempt_id, lease_epoch, config_generation_id, config_source_revision,
                        content, content_hash, raw_payload_json, visibility, created_at, updated_at
                     FROM {table}
                     WHERE workspace_id = $1 AND event_type IN ('worker.recovery.registered', 'worker.ordinary.recovery.registered', 'worker.operator.recovery.registered') AND id > $2
                     ORDER BY id ASC LIMIT $3"
                );
                client.query(&query, &[&workspace_id, &after_id, &limit])?
                    .iter().map(Self::row_to_message_event).collect()
            })
        })
        .await?
    }

    pub(super) async fn find_owned_message_event_by_idempotency_key_impl(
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

    pub(super) async fn find_owned_message_event_impl(
        &self,
        workspace_id: &str,
        owner_id: &str,
        event_id: &str,
    ) -> Result<Option<MessageEvent>> {
        let client = self.client.clone();
        let qualified_message_events_table = self.qualified_message_events_table.clone();
        let workspace_id = workspace_id.to_string();
        if workspace_id.is_empty() || owner_id.is_empty() || event_id.is_empty() {
            return Ok(None);
        }
        let owner_id = owner_id.to_string();
        let event_id = event_id.to_string();
        tokio::task::spawn_blocking(move || {
            client.with_client(|client| {
                let stmt = format!(
                    "SELECT id, event_id, idempotency_key, workspace_id, owner_id, source, channel, session_key,
                            parent_session_key, run_id, parent_run_id, agent_id, persona_id,
                            sender, recipient, role, event_type, source_ref_json, subject_ref_json,
                            goal_id, causation_event_id, correlation_id, attempt_id, lease_epoch, config_generation_id, config_source_revision,
                            content, content_hash, raw_payload_json, visibility, created_at, updated_at
                     FROM {qualified_message_events_table}
                     WHERE workspace_id = $1 AND owner_id = $2 AND event_id = $3
                     LIMIT 1"
                );
                client
                    .query_opt(&stmt, &[&workspace_id, &owner_id, &event_id])?
                    .map(|row| Self::row_to_message_event(&row))
                    .transpose()
            })
        })
        .await?
    }

    pub(super) async fn list_owned_message_events_by_type_impl(
        &self,
        workspace_id: &str,
        owner_id: &str,
        event_type: &str,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<MessageEvent>> {
        anyhow::ensure!(
            !workspace_id.is_empty()
                && !owner_id.is_empty()
                && !event_type.is_empty()
                && after_id >= 0
                && (1..=100).contains(&limit),
            "owned event listing requires workspace, owner, type, nonnegative cursor and limit 1..=100"
        );
        let workspace_id = workspace_id.to_owned();
        let owner_id = owner_id.to_owned();
        let event_type = event_type.to_owned();
        let limit = i64::try_from(limit)?;
        let client = self.client.clone();
        let table = self.qualified_message_events_table.clone();
        tokio::task::spawn_blocking(move || {
            client.with_client(|client| {
                let query = format!(
                    "SELECT id, event_id, idempotency_key, workspace_id, owner_id, source, channel, session_key,
                        parent_session_key, run_id, parent_run_id, agent_id, persona_id,
                        sender, recipient, role, event_type, source_ref_json, subject_ref_json,
                        goal_id, causation_event_id, correlation_id, attempt_id, lease_epoch, config_generation_id, config_source_revision,
                        content, content_hash, raw_payload_json, visibility, created_at, updated_at
                     FROM {table}
                     WHERE workspace_id = $1 AND owner_id = $2 AND event_type = $3 AND id > $4
                     ORDER BY id ASC LIMIT $5"
                );
                client
                    .query(&query, &[&workspace_id, &owner_id, &event_type, &after_id, &limit])?
                    .iter()
                    .map(Self::row_to_message_event)
                    .collect()
            })
        })
        .await?
    }

    pub(super) async fn list_message_events_since_impl(
        &self,
        principal: &MemoryPrincipal,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<MessageEvent>> {
        principal.reject_named_scope()?;
        let client = self.client.clone();
        let qualified_message_events_table = self.qualified_message_events_table.clone();
        let principal = principal.clone();
        let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let system_allowed = Self::is_system_principal(&principal);

        let legacy_session_keys = Self::legacy_session_key_params(&principal);
        // Canonical key keeps its `$5` binding; legacy key(s) bind at trailing
        // placeholders starting at `$9` (after limit at `$8`).
        let session_indices = Self::session_indices(5, 9, &principal, &legacy_session_keys);
        let session_fragment =
            crate::memory::session_predicate::session_visibility_or_fragment(PG_DIALECT, &session_indices);
        let owner_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            Self::owner_index(9, legacy_session_keys.len()),
            principal.require_owner_match,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );
        // OV-E (OQ-1): the `private` arm requires the owner for every reader,
        // isolated or not, and admits nothing to a reader without one. Same
        // placeholder as `owner_fragment`, so one bound value serves both.
        let owner_required_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            Self::owner_index(9, legacy_session_keys.len()),
            true,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );

        tokio::task::spawn_blocking(move || -> Result<Vec<MessageEvent>> {
            let stmt = format!(
                "
                SELECT id, event_id, idempotency_key, workspace_id, owner_id, source, channel, session_key,
                       parent_session_key, run_id, parent_run_id, agent_id, persona_id,
                       sender, recipient, role, event_type, source_ref_json, subject_ref_json,
                       goal_id, causation_event_id, correlation_id, attempt_id, lease_epoch, config_generation_id, config_source_revision,
                       content, content_hash, raw_payload_json, visibility, created_at, updated_at
                FROM {qualified_message_events_table}
                WHERE id > $1
                  AND (
                      visibility = 'global'
                      OR (
                          workspace_id = $2
                          AND (
                              visibility = 'workspace'{owner_fragment}
                              OR (visibility = 'agent' AND (
                                  ($3::TEXT IS NOT NULL AND agent_id = $3)
                                  OR ($4::TEXT IS NOT NULL AND persona_id = $4)
                              ))
                              OR (visibility = 'session' AND {session_fragment}{owner_fragment})
                              OR (visibility = 'private' AND (
                                  ($3::TEXT IS NOT NULL AND agent_id = $3)
                                  OR ($4::TEXT IS NOT NULL AND persona_id = $4)
                                  OR ($6::TEXT IS NOT NULL AND sender = $6)
                              ){owner_required_fragment})
                              OR (visibility = 'system' AND $7::BOOLEAN)
                          )
                      )
                  )
                ORDER BY id ASC
                LIMIT $8
                ",
                session_fragment = session_fragment.sql,
                owner_fragment = owner_fragment.sql,
                owner_required_fragment = owner_required_fragment.sql,
            );
            let rows = client.with_client(|client| {
                let mut bind: Vec<&(dyn postgres::types::ToSql + Sync)> = vec![
                    &after_id,
                    &principal.workspace_id,
                    &principal.agent_id,
                    &principal.persona_id,
                    &principal.session_key,
                    &principal.sender,
                    &system_allowed,
                    &limit_i64,
                ];
                for key in &legacy_session_keys {
                    bind.push(key);
                }
                if owner_required_fragment.bound_owner {
                    bind.push(&principal.owner_id);
                }
                Ok(client.query(&stmt, &bind)?)
            })?;
            rows.iter()
                .map(Self::row_to_message_event)
                .collect::<Result<Vec<MessageEvent>>>()
        })
        .await?
    }

    pub(super) async fn list_message_events_recent_impl(
        &self,
        principal: &MemoryPrincipal,
        limit: usize,
    ) -> Result<Vec<MessageEvent>> {
        let client = self.client.clone();
        let qualified_message_events_table = self.qualified_message_events_table.clone();
        let principal = principal.clone();
        let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let system_allowed = Self::is_system_principal(&principal);

        let legacy_session_keys = Self::legacy_session_key_params(&principal);
        // Canonical key keeps its `$4` binding; legacy key(s) bind at trailing
        // placeholders starting at `$8` (after limit at `$7`).
        let session_indices = Self::session_indices(4, 8, &principal, &legacy_session_keys);
        let session_fragment =
            crate::memory::session_predicate::session_visibility_or_fragment(PG_DIALECT, &session_indices);
        let owner_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            Self::owner_index(8, legacy_session_keys.len()),
            principal.require_owner_match,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );
        // OV-E (OQ-1): the `private` arm requires the owner for every reader,
        // isolated or not, and admits nothing to a reader without one. Same
        // placeholder as `owner_fragment`, so one bound value serves both.
        let owner_required_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            Self::owner_index(8, legacy_session_keys.len()),
            true,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );

        tokio::task::spawn_blocking(move || -> Result<Vec<MessageEvent>> {
            let stmt = format!(
                "
                SELECT id, event_id, idempotency_key, workspace_id, owner_id, source, channel, session_key,
                       parent_session_key, run_id, parent_run_id, agent_id, persona_id,
                       sender, recipient, role, event_type, source_ref_json, subject_ref_json,
                       goal_id, causation_event_id, correlation_id, attempt_id, lease_epoch, config_generation_id, config_source_revision,
                       content, content_hash, raw_payload_json, visibility, created_at, updated_at
                FROM {qualified_message_events_table}
                WHERE (
                      visibility = 'global'
                      OR (
                          workspace_id = $1
                          AND (
                              visibility = 'workspace'{owner_fragment}
                              OR (visibility = 'agent' AND (
                                  ($2::TEXT IS NOT NULL AND agent_id = $2)
                                  OR ($3::TEXT IS NOT NULL AND persona_id = $3)
                              ))
                              OR (visibility = 'session' AND {session_fragment}{owner_fragment})
                              OR (visibility = 'private' AND (
                                  ($2::TEXT IS NOT NULL AND agent_id = $2)
                                  OR ($3::TEXT IS NOT NULL AND persona_id = $3)
                                  OR ($5::TEXT IS NOT NULL AND sender = $5)
                              ){owner_required_fragment})
                              OR (visibility = 'system' AND $6::BOOLEAN)
                          )
                      )
                  )
                ORDER BY id DESC
                LIMIT $7
                ",
                session_fragment = session_fragment.sql,
                owner_fragment = owner_fragment.sql,
                owner_required_fragment = owner_required_fragment.sql,
            );
            let rows = client.with_client(|client| {
                let mut bind: Vec<&(dyn postgres::types::ToSql + Sync)> = vec![
                    &principal.workspace_id,
                    &principal.agent_id,
                    &principal.persona_id,
                    &principal.session_key,
                    &principal.sender,
                    &system_allowed,
                    &limit_i64,
                ];
                for key in &legacy_session_keys {
                    bind.push(key);
                }
                if owner_required_fragment.bound_owner {
                    bind.push(&principal.owner_id);
                }
                Ok(client.query(&stmt, &bind)?)
            })?;
            rows.iter()
                .map(Self::row_to_message_event)
                .collect::<Result<Vec<MessageEvent>>>()
        })
        .await?
    }

    pub(super) async fn list_message_events_time_range_impl(
        &self,
        principal: &MemoryPrincipal,
        descendant_workspace_root: Option<&str>,
        start: &str,
        end: &str,
        limit: usize,
    ) -> Result<Vec<MessageEvent>> {
        let client = self.client.clone();
        let qualified_message_events_table = self.qualified_message_events_table.clone();
        let principal = principal.clone();
        let descendant_workspace_root = descendant_workspace_root.map(str::to_string);
        let start = chrono::DateTime::parse_from_rfc3339(start)?.with_timezone(&chrono::Utc);
        let end = chrono::DateTime::parse_from_rfc3339(end)?.with_timezone(&chrono::Utc);
        let limit_i64 = i64::try_from(limit.clamp(1, 100_000)).unwrap_or(100_000);
        let system_allowed = Self::is_system_principal(&principal);
        anyhow::ensure!(
            descendant_workspace_root.is_none() || system_allowed,
            "descendant workspace event queries require a system principal"
        );
        let descendant_pattern = descendant_workspace_root.as_ref().map(|root| {
            let escaped = root.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            format!("{escaped}{}%", std::path::MAIN_SEPARATOR)
        });
        let legacy_session_keys = Self::legacy_session_key_params(&principal);
        let mut session_indices = Self::session_indices(4, 12, &principal, &legacy_session_keys);
        // This query has fixed placeholders after the session key. Keep $4 in
        // the predicate even when it is NULL so PostgreSQL can infer its type.
        if session_indices.is_empty() {
            session_indices.push(4);
        }
        let session_fragment =
            crate::memory::session_predicate::session_visibility_or_fragment(PG_DIALECT, &session_indices);
        let owner_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            Self::owner_index(12, legacy_session_keys.len()),
            principal.require_owner_match,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );
        // OV-E (OQ-1): the `private` arm requires the owner for every reader,
        // isolated or not, and admits nothing to a reader without one. Same
        // placeholder as `owner_fragment`, so one bound value serves both.
        let owner_required_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            Self::owner_index(12, legacy_session_keys.len()),
            true,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );

        tokio::task::spawn_blocking(move || -> Result<Vec<MessageEvent>> {
            let stmt = format!(
                "
                SELECT id, event_id, idempotency_key, workspace_id, owner_id, source, channel, session_key,
                       parent_session_key, run_id, parent_run_id, agent_id, persona_id,
                       sender, recipient, role, event_type, source_ref_json, subject_ref_json,
                       goal_id, causation_event_id, correlation_id, attempt_id, lease_epoch, config_generation_id, config_source_revision,
                       content, content_hash, raw_payload_json, visibility, created_at, updated_at
                FROM {qualified_message_events_table}
                WHERE created_at >= $9 AND created_at < $10
                  AND (
                      visibility = 'global'
                      OR (
                          (
                              workspace_id = $1
                              OR ($6::BOOLEAN AND $7::TEXT IS NOT NULL AND (
                                  workspace_id = $7 OR workspace_id LIKE $8 ESCAPE '\\'
                              ))
                          )
                          AND (
                              ($6::BOOLEAN AND $7::TEXT IS NOT NULL)
                              OR visibility = 'workspace'{owner_fragment}
                              OR (visibility = 'agent' AND (
                                  ($2::TEXT IS NOT NULL AND agent_id = $2)
                                  OR ($3::TEXT IS NOT NULL AND persona_id = $3)
                              ))
                              OR (visibility = 'session' AND {session_fragment}{owner_fragment})
                              OR (visibility = 'private' AND (
                                  ($2::TEXT IS NOT NULL AND agent_id = $2)
                                  OR ($3::TEXT IS NOT NULL AND persona_id = $3)
                                  OR ($5::TEXT IS NOT NULL AND sender = $5)
                              ){owner_required_fragment})
                              OR (visibility = 'system' AND $6::BOOLEAN)
                          )
                      )
                )
                ORDER BY created_at ASC, id ASC
                LIMIT $11
                ",
                session_fragment = session_fragment.sql,
                owner_fragment = owner_fragment.sql,
                owner_required_fragment = owner_required_fragment.sql,
            );
            let rows = client.with_client(|client| {
                let mut bind: Vec<&(dyn postgres::types::ToSql + Sync)> = vec![
                    &principal.workspace_id,
                    &principal.agent_id,
                    &principal.persona_id,
                    &principal.session_key,
                    &principal.sender,
                    &system_allowed,
                    &descendant_workspace_root,
                    &descendant_pattern,
                    &start,
                    &end,
                    &limit_i64,
                ];
                for key in &legacy_session_keys {
                    bind.push(key);
                }
                if owner_required_fragment.bound_owner {
                    bind.push(&principal.owner_id);
                }
                Ok(client.query(&stmt, &bind)?)
            })?;
            rows.iter().map(Self::row_to_message_event).collect::<Result<Vec<_>>>()
        })
        .await?
    }

    pub(super) async fn load_recent_shared_context_impl(&self, query: SharedContextQuery) -> Result<Vec<MessageEvent>> {
        let client = self.client.clone();
        let qualified_message_events_table = self.qualified_message_events_table.clone();
        let principal = query.principal;
        let after_id = query.since_event_id.unwrap_or(0);
        let limit_i64 = i64::try_from(query.limit.max(1)).unwrap_or(i64::MAX);
        let system_allowed = Self::is_system_principal(&principal);
        let include_roles = query
            .include_roles
            .into_iter()
            .map(|role| role.trim().to_ascii_lowercase())
            .filter(|role| !role.is_empty())
            .collect::<std::collections::HashSet<_>>();

        let legacy_session_keys = Self::legacy_session_key_params(&principal);
        // Canonical key keeps its `$5` binding; legacy key(s) bind at trailing
        // placeholders starting at `$9` (after limit at `$8`).
        let session_indices = Self::session_indices(5, 9, &principal, &legacy_session_keys);
        let session_fragment =
            crate::memory::session_predicate::session_visibility_or_fragment(PG_DIALECT, &session_indices);
        let owner_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            Self::owner_index(9, legacy_session_keys.len()),
            principal.require_owner_match,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );
        // OV-E (OQ-1): the `private` arm requires the owner for every reader,
        // isolated or not, and admits nothing to a reader without one. Same
        // placeholder as `owner_fragment`, so one bound value serves both.
        let owner_required_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            Self::owner_index(9, legacy_session_keys.len()),
            true,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );

        tokio::task::spawn_blocking(move || -> Result<Vec<MessageEvent>> {
            let stmt = format!(
                "
                SELECT id, event_id, idempotency_key, workspace_id, owner_id, source, channel, session_key,
                       parent_session_key, run_id, parent_run_id, agent_id, persona_id,
                       sender, recipient, role, event_type, source_ref_json, subject_ref_json,
                       goal_id, causation_event_id, correlation_id, attempt_id, lease_epoch, config_generation_id, config_source_revision,
                       content, content_hash, raw_payload_json, visibility, created_at, updated_at
                FROM {qualified_message_events_table}
                WHERE id > $1
                  AND (
                      visibility = 'global'
                      OR (
                          workspace_id = $2
                          AND (
                              visibility = 'workspace'{owner_required_fragment}
                              OR (visibility = 'agent' AND (
                                  ($3::TEXT IS NOT NULL AND agent_id = $3)
                                  OR ($4::TEXT IS NOT NULL AND persona_id = $4)
                              ))
                              OR (visibility = 'session' AND {session_fragment}{owner_fragment})
                              OR (visibility = 'private' AND (
                                  ($3::TEXT IS NOT NULL AND agent_id = $3)
                                  OR ($4::TEXT IS NOT NULL AND persona_id = $4)
                                  OR ($6::TEXT IS NOT NULL AND sender = $6)
                              ){owner_required_fragment})
                              OR (visibility = 'system' AND $7::BOOLEAN)
                          )
                      )
                  )
                ORDER BY id DESC
                LIMIT $8
                ",
                session_fragment = session_fragment.sql,
                owner_fragment = owner_fragment.sql,
                owner_required_fragment = owner_required_fragment.sql,
            );
            let rows = client.with_client(|client| {
                let mut bind: Vec<&(dyn postgres::types::ToSql + Sync)> = vec![
                    &after_id,
                    &principal.workspace_id,
                    &principal.agent_id,
                    &principal.persona_id,
                    &principal.session_key,
                    &principal.sender,
                    &system_allowed,
                    &limit_i64,
                ];
                for key in &legacy_session_keys {
                    bind.push(key);
                }
                if owner_required_fragment.bound_owner {
                    bind.push(&principal.owner_id);
                }
                Ok(client.query(&stmt, &bind)?)
            })?;
            let mut events = rows
                .iter()
                .map(Self::row_to_message_event)
                .collect::<Result<Vec<MessageEvent>>>()?;
            events.reverse();
            if include_roles.is_empty() {
                return Ok(events);
            }
            Ok(events
                .into_iter()
                .filter(|event| include_roles.contains(&event.role.to_ascii_lowercase()))
                .collect())
        })
        .await?
    }

    pub(super) async fn load_recent_session_context_impl(
        &self,
        query: SessionContextQuery,
    ) -> Result<Vec<MessageEvent>> {
        let mut events = self.load_session_context_before(query, i64::MAX).await?;
        events.reverse();
        Ok(events)
    }

    pub(super) async fn load_session_context_before_impl(
        &self,
        query: SessionContextQuery,
        before_id: i64,
    ) -> Result<Vec<MessageEvent>> {
        let Some(session_key) = query.principal.session_key.clone() else {
            return Ok(Vec::new());
        };
        let client = self.client.clone();
        let qualified_message_events_table = self.qualified_message_events_table.clone();
        let principal = query.principal;
        let after_id = query.since_event_id.unwrap_or(0);
        let limit_i64 = i64::try_from(query.limit.max(1)).unwrap_or(i64::MAX);
        let system_allowed = Self::is_system_principal(&principal);
        let include_roles = query
            .include_roles
            .into_iter()
            .map(|role| role.trim().to_ascii_lowercase())
            .filter(|role| !role.is_empty())
            .collect::<std::collections::BTreeSet<_>>();

        let legacy_session_keys = Self::legacy_session_key_params(&principal);
        // Canonical key keeps its `$3` binding; legacy key(s) bind at trailing
        // placeholders starting at `$9` (after limit at `$8`). The top-level
        // `session_key` hard filter becomes an `IN (...)` read-merge union.
        let mut session_indices = vec![3usize];
        for offset in 0..legacy_session_keys.len() {
            session_indices.push(9 + offset);
        }
        let session_fragment =
            crate::memory::session_predicate::session_key_match_fragment(PG_DIALECT, &session_indices);
        let owner_index = Self::owner_index(9, legacy_session_keys.len());
        let owner_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            owner_index,
            principal.require_owner_match,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );
        // OV-E (OQ-1): the `private` arm requires the owner for every reader,
        // isolated or not, and admits nothing to a reader without one. Same
        // placeholder as `owner_fragment`, so one bound value serves both.
        let owner_required_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            owner_index,
            true,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );
        let first_role_index = owner_index + usize::from(owner_required_fragment.bound_owner);
        let role_fragment = if include_roles.is_empty() {
            "TRUE".to_string()
        } else {
            format!(
                "role IN ({})",
                (first_role_index..first_role_index + include_roles.len())
                    .map(|index| format!("${index}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        // OV-C: `workspace` is owner-qualified for an owner-isolated reader;
        // every other reader's statement is byte-identical.
        let shared_tiers_arm = crate::memory::owner_predicate::session_context_shared_tiers(&owner_fragment);
        let before_index = first_role_index + include_roles.len();

        tokio::task::spawn_blocking(move || -> Result<Vec<MessageEvent>> {
            let stmt = format!(
                "
                SELECT id, event_id, idempotency_key, workspace_id, owner_id, source, channel, session_key,
                       parent_session_key, run_id, parent_run_id, agent_id, persona_id,
                       sender, recipient, role, event_type, source_ref_json, subject_ref_json,
                       goal_id, causation_event_id, correlation_id, attempt_id, lease_epoch, config_generation_id, config_source_revision,
                       content, content_hash, raw_payload_json, visibility, created_at, updated_at
                FROM {qualified_message_events_table}
                WHERE id > $1
                  AND workspace_id = $2
                  AND {session_fragment}
                  AND {role_fragment}
                  AND (
                      {shared_tiers_arm}
                      OR (visibility = 'agent' AND (
                          ($4::TEXT IS NOT NULL AND agent_id = $4)
                          OR ($5::TEXT IS NOT NULL AND persona_id = $5)
                      ))
                      OR (visibility = 'session'{owner_fragment})
                      OR (visibility = 'private' AND (
                          ($4::TEXT IS NOT NULL AND agent_id = $4)
                          OR ($5::TEXT IS NOT NULL AND persona_id = $5)
                          OR ($6::TEXT IS NOT NULL AND sender = $6)
                      ){owner_required_fragment})
                      OR (visibility = 'system' AND $7::BOOLEAN)
                  )
                  AND id < ${before_index}
                ORDER BY id DESC
                LIMIT $8
                ",
                session_fragment = session_fragment.sql,
                role_fragment = role_fragment,
                owner_fragment = owner_fragment.sql,
                owner_required_fragment = owner_required_fragment.sql,
            );
            let rows = client.with_client(|client| {
                let mut bind: Vec<&(dyn postgres::types::ToSql + Sync)> = vec![
                    &after_id,
                    &principal.workspace_id,
                    &session_key,
                    &principal.agent_id,
                    &principal.persona_id,
                    &principal.sender,
                    &system_allowed,
                    &limit_i64,
                ];
                for key in &legacy_session_keys {
                    bind.push(key);
                }
                if owner_required_fragment.bound_owner {
                    bind.push(&principal.owner_id);
                }
                for role in &include_roles {
                    bind.push(role);
                }
                bind.push(&before_id);
                Ok(client.query(&stmt, &bind)?)
            })?;
            rows.iter()
                .map(Self::row_to_message_event)
                .collect::<Result<Vec<MessageEvent>>>()
        })
        .await?
    }

    pub(super) async fn append_memory_event_impl(&self, input: MemoryEventInput) -> Result<MemoryEvent> {
        let client = self.client.clone();
        let qualified_memory_events_table = self.qualified_memory_events_table.clone();

        tokio::task::spawn_blocking(move || -> Result<MemoryEvent> {
            let now = Utc::now();
            let event_id = input.event_id.unwrap_or_else(|| Uuid::new_v4().to_string());
            let insert_stmt = format!(
                "
                INSERT INTO {qualified_memory_events_table} (
                    event_id, workspace_id, owner_id, event_type, subject_table, subject_id,
                    session_key, run_id, parent_run_id, agent_id, persona_id, visibility, payload_json, created_at
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
                ON CONFLICT (event_id) DO NOTHING
                "
            );
            let select_stmt = format!(
                "
                SELECT id, event_id, workspace_id, owner_id, event_type, subject_table, subject_id,
                       session_key, run_id, parent_run_id, agent_id, persona_id, visibility, payload_json, created_at
                FROM {qualified_memory_events_table}
                WHERE event_id = $1
                LIMIT 1
                "
            );
            client.with_client(|client| {
                client.execute(
                    &insert_stmt,
                    &[
                        &event_id,
                        &input.workspace_id,
                        &input.owner_id,
                        &input.event_type,
                        &input.subject_table,
                        &input.subject_id,
                        &input.session_key,
                        &input.run_id,
                        &input.parent_run_id,
                        &input.agent_id,
                        &input.persona_id,
                        &input.visibility.as_str(),
                        &input.payload_json,
                        &now,
                    ],
                )?;
                let row = client.query_one(&select_stmt, &[&event_id])?;
                Self::row_to_memory_event(&row)
            })
        })
        .await?
    }

    pub(super) async fn list_memory_events_since_impl(
        &self,
        principal: &MemoryPrincipal,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<MemoryEvent>> {
        let client = self.client.clone();
        let qualified_memory_events_table = self.qualified_memory_events_table.clone();
        let principal = principal.clone();
        let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let system_allowed = Self::is_system_principal(&principal);

        // C03: the owner parameter binds at the first free trailing slot (`$8`).
        let owner_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            8,
            principal.require_owner_match,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );
        // OV-E (OQ-1): the `private` arm requires the owner for every reader,
        // isolated or not, and admits nothing to a reader without one. Same
        // placeholder as `owner_fragment`, so one bound value serves both.
        let owner_required_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            8,
            true,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );

        tokio::task::spawn_blocking(move || -> Result<Vec<MemoryEvent>> {
            let stmt = format!(
                "
                SELECT id, event_id, workspace_id, owner_id, event_type, subject_table, subject_id,
                       session_key, run_id, parent_run_id, agent_id, persona_id, visibility, payload_json, created_at
                FROM {qualified_memory_events_table}
                WHERE id > $1
                  AND (
                      visibility = 'global'
                      OR (
                          workspace_id = $2
                          AND (
                              visibility = 'workspace'{owner_fragment}
                              OR (visibility = 'agent' AND (
                                  ($3::TEXT IS NOT NULL AND agent_id = $3)
                                  OR ($4::TEXT IS NOT NULL AND persona_id = $4)
                              ))
                              OR (visibility = 'session' AND $5::TEXT IS NOT NULL AND session_key = $5{owner_fragment})
                              OR (visibility = 'private' AND (
                                  ($3::TEXT IS NOT NULL AND agent_id = $3)
                                  OR ($4::TEXT IS NOT NULL AND persona_id = $4)
                                  OR (event_type = 'document.ingested' AND agent_id IS NULL AND persona_id IS NULL)
                              ){owner_required_fragment})
                              OR (visibility = 'system' AND $6::BOOLEAN)
                          )
                      )
                  )
                ORDER BY id ASC
                LIMIT $7
                ",
                owner_fragment = owner_fragment.sql,
                owner_required_fragment = owner_required_fragment.sql,
            );
            let rows = client.with_client(|client| {
                let mut bind: Vec<&(dyn postgres::types::ToSql + Sync)> = vec![
                    &after_id,
                    &principal.workspace_id,
                    &principal.agent_id,
                    &principal.persona_id,
                    &principal.session_key,
                    &system_allowed,
                    &limit_i64,
                ];
                if owner_required_fragment.bound_owner {
                    bind.push(&principal.owner_id);
                }
                Ok(client.query(&stmt, &bind)?)
            })?;
            rows.iter()
                .map(Self::row_to_memory_event)
                .collect::<Result<Vec<MemoryEvent>>>()
        })
        .await?
    }

    pub(super) async fn list_memory_events_recent_impl(
        &self,
        principal: &MemoryPrincipal,
        limit: usize,
    ) -> Result<Vec<MemoryEvent>> {
        let client = self.client.clone();
        let qualified_memory_events_table = self.qualified_memory_events_table.clone();
        let principal = principal.clone();
        let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let system_allowed = Self::is_system_principal(&principal);

        // C03: the owner parameter binds at the first free trailing slot (`$7`).
        let owner_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            7,
            principal.require_owner_match,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );
        // OV-E (OQ-1): the `private` arm requires the owner for every reader,
        // isolated or not, and admits nothing to a reader without one. Same
        // placeholder as `owner_fragment`, so one bound value serves both.
        let owner_required_fragment = crate::memory::owner_predicate::owner_match_suffix(
            PG_DIALECT,
            7,
            true,
            crate::memory::owner_predicate::has_owner_id(&principal),
        );

        tokio::task::spawn_blocking(move || -> Result<Vec<MemoryEvent>> {
            let stmt = format!(
                "
                SELECT id, event_id, workspace_id, owner_id, event_type, subject_table, subject_id,
                       session_key, run_id, parent_run_id, agent_id, persona_id, visibility, payload_json, created_at
                FROM {qualified_memory_events_table}
                WHERE (
                      visibility = 'global'
                      OR (
                          workspace_id = $1
                          AND (
                              visibility = 'workspace'{owner_fragment}
                              OR (visibility = 'agent' AND (
                                  ($2::TEXT IS NOT NULL AND agent_id = $2)
                                  OR ($3::TEXT IS NOT NULL AND persona_id = $3)
                              ))
                              OR (visibility = 'session' AND $4::TEXT IS NOT NULL AND session_key = $4{owner_fragment})
                              OR (visibility = 'private' AND (
                                  ($2::TEXT IS NOT NULL AND agent_id = $2)
                                  OR ($3::TEXT IS NOT NULL AND persona_id = $3)
                                  OR (event_type = 'document.ingested' AND agent_id IS NULL AND persona_id IS NULL)
                              ){owner_required_fragment})
                              OR (visibility = 'system' AND $5::BOOLEAN)
                          )
                      )
                  )
                ORDER BY id DESC
                LIMIT $6
                ",
                owner_fragment = owner_fragment.sql,
                owner_required_fragment = owner_required_fragment.sql,
            );
            let rows = client.with_client(|client| {
                let mut bind: Vec<&(dyn postgres::types::ToSql + Sync)> = vec![
                    &principal.workspace_id,
                    &principal.agent_id,
                    &principal.persona_id,
                    &principal.session_key,
                    &system_allowed,
                    &limit_i64,
                ];
                if owner_required_fragment.bound_owner {
                    bind.push(&principal.owner_id);
                }
                Ok(client.query(&stmt, &bind)?)
            })?;
            rows.iter()
                .map(Self::row_to_memory_event)
                .collect::<Result<Vec<MemoryEvent>>>()
        })
        .await?
    }
}
