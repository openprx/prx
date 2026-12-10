//! Postgres `Memory` method bodies: recall group.
use crate::memory::postgres::{POSTGRES_BYTEA_FALLBACK_CANDIDATE_CAP, PostgresMemory, scope_params_to_strings};
use crate::memory::{
    principal::MemoryWriteContext,
    traits::{Memory, MemoryCategory, MemoryEntry, MemoryPrincipal, MemoryReadMode},
    vector,
};
use anyhow::{Context, Result};
use std::sync::Arc;
use std::time::Instant;

impl PostgresMemory {
    pub(super) async fn recall_impl(
        &self,
        query: &str,
        limit: usize,
        session_id: Option<&str>,
    ) -> Result<Vec<MemoryEntry>> {
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let query = query.trim().to_string();
        let sid = session_id.map(str::to_string);
        let query_embedding = if query.is_empty() {
            None
        } else {
            self.get_or_compute_embedding(&query, None, None, true).await?
        };
        let embedding_provider = self.embedding_provider_name();
        let embedding_model = self.embedding_model_name();
        let embedding_dimensions = self.embedder.dimensions();
        let embedding_dimensions_i64 = self.embedding_dimensions_i64();
        let vector_weight = f64::from(self.vector_weight);
        let keyword_weight = f64::from(self.keyword_weight);
        let pgvector_available = self.pgvector_available;
        let query_vector = query_embedding
            .as_ref()
            .and_then(|embedding| Self::pgvector_literal(embedding));

        tokio::task::spawn_blocking(move || -> Result<Vec<MemoryEntry>> {
            let stmt = format!(
                "
                SELECT id, key, content, category, created_at, session_id,
                       (
                         CASE WHEN key ILIKE '%' || $1 || '%' THEN 2.0 ELSE 0.0 END +
                         CASE WHEN content ILIKE '%' || $1 || '%' THEN 1.0 ELSE 0.0 END
                       ) AS score,
                       useful_count, source_event_id
                FROM {qualified_table}
                WHERE ($2::TEXT IS NULL OR session_id = $2)
                  AND ($1 = '' OR key ILIKE '%' || $1 || '%' OR content ILIKE '%' || $1 || '%')
                ORDER BY score DESC, updated_at DESC
                LIMIT $3
                "
            );

            #[allow(clippy::cast_possible_wrap)]
            let limit_i64 = limit as i64;

            let rows = client.with_client(|client| Ok(client.query(&stmt, &[&query, &sid, &limit_i64])?))?;
            let mut by_id = std::collections::HashMap::<String, MemoryEntry>::new();
            for row in &rows {
                let mut entry = Self::row_to_entry(row)?;
                entry.score = entry.score.map(|score| score * keyword_weight);
                by_id.insert(entry.id.clone(), entry);
            }

            if let Some(query_embedding) = query_embedding {
                if pgvector_available {
                    if let Some(query_vector) = query_vector.as_ref() {
                        let vector_stmt = format!(
                            "
                            SELECT id, key, content, category, created_at, session_id,
                                   (1.0 - (embedding_vector <=> $1::text::vector))::DOUBLE PRECISION AS score,
                                   useful_count, source_event_id
                            FROM {qualified_table}
                            WHERE embedding_vector IS NOT NULL
                              AND embedding_provider = $2
                              AND embedding_model = $3
                              AND embedding_dimensions = $4
                              AND ($5::TEXT IS NULL OR session_id = $5)
                            ORDER BY embedding_vector <=> $1::text::vector
                            LIMIT $6
                            "
                        );
                        let candidate_limit = limit_i64.saturating_mul(4).max(limit_i64);
                        let vector_rows = client.with_client(|client| {
                            Ok(client.query(
                                &vector_stmt,
                                &[
                                    query_vector,
                                    &embedding_provider,
                                    &embedding_model,
                                    &embedding_dimensions_i64,
                                    &sid,
                                    &candidate_limit,
                                ],
                            )?)
                        })?;
                        for row in &vector_rows {
                            let score: f64 = row.try_get(6).unwrap_or(0.0);
                            let score = score * vector_weight;
                            if score <= 0.0 {
                                continue;
                            }
                            let mut entry = Self::row_to_entry(row)?;
                            entry.score = Some(score);
                            by_id
                                .entry(entry.id.clone())
                                .and_modify(|existing| {
                                    let combined = existing.score.unwrap_or(0.0) + score;
                                    existing.score = Some(combined);
                                })
                                .or_insert(entry);
                        }
                    }
                } else {
                    // FIX-P2-03: BYTEA fallback (no pgvector). SQL *cannot* order
                    // by vector distance here, so we fetch a bounded candidate set
                    // and re-rank it in-process by cosine similarity below. The
                    // LIMIT is a pure safety valve against an unbounded full-table
                    // scan (DoS), NOT a relevance filter — it is deliberately set far
                    // larger than the pgvector path's `4 * limit` so the in-process
                    // re-rank still sees enough genuinely-similar rows and we do not
                    // truncate "older but more similar" records on recency. The cap
                    // applies *after* the scope/owner/session WHERE filter. Ordering
                    // by id keeps the (cap-only) truncation deterministic without
                    // masquerading recency as similarity. This is the documented
                    // degradation tradeoff of running without pgvector.
                    let candidate_limit = POSTGRES_BYTEA_FALLBACK_CANDIDATE_CAP;
                    let vector_stmt = format!(
                        "
                        SELECT id, key, content, category, created_at, session_id,
                               NULL::DOUBLE PRECISION AS score,
                               useful_count,
                               embedding, source_event_id
                        FROM {qualified_table}
                        WHERE embedding IS NOT NULL
                          AND embedding_provider = $1
                          AND embedding_model = $2
                          AND embedding_dimensions = $3
                          AND ($4::TEXT IS NULL OR session_id = $4)
                        ORDER BY id
                        LIMIT $5
                        "
                    );
                    let vector_rows = client.with_client(|client| {
                        Ok(client.query(
                            &vector_stmt,
                            &[
                                &embedding_provider,
                                &embedding_model,
                                &embedding_dimensions_i64,
                                &sid,
                                &candidate_limit,
                            ],
                        )?)
                    })?;
                    for row in &vector_rows {
                        let embedding_blob: Vec<u8> = row.get(8);
                        let embedding = vector::bytes_to_vec(&embedding_blob);
                        if embedding.len() != embedding_dimensions {
                            tracing::debug!(
                                memory_id = %crate::agent::diagnostics::text_class(&row.get::<_, String>(0)),
                                expected_dimensions = embedding_dimensions,
                                actual_dimensions = embedding.len(),
                                "Skipping stale Postgres memory embedding with mismatched dimensions"
                            );
                            continue;
                        }
                        let score = f64::from(vector::cosine_similarity(&query_embedding, &embedding)) * vector_weight;
                        if score <= 0.0 {
                            continue;
                        }
                        let mut entry = Self::row_to_entry(row)?;
                        entry.score = Some(score);
                        by_id
                            .entry(entry.id.clone())
                            .and_modify(|existing| {
                                let combined = existing.score.unwrap_or(0.0) + score;
                                existing.score = Some(combined);
                            })
                            .or_insert(entry);
                    }
                }
            }

            let mut entries: Vec<MemoryEntry> = by_id.into_values().collect();
            entries.sort_by(|a, b| {
                let left = a.score.unwrap_or(0.0);
                let right = b.score.unwrap_or(0.0);
                right.partial_cmp(&left).unwrap_or(std::cmp::Ordering::Equal)
            });
            entries.truncate(limit.max(1));
            Ok(entries)
        })
        .await?
    }

    pub(super) async fn read_router_history_impl(
        &self,
        evidence: super::super::super::router_history::RouterHistoryReadEvidence,
        deadline: std::time::Instant,
    ) -> anyhow::Result<super::super::super::router_history::RouterHistoryRead> {
        self.router_history_read(evidence, deadline).await
    }

    pub(super) async fn commit_router_history_impl(
        &self,
        evidence: &super::super::super::router_history::RouterHistoryWriteEvidence,
        deadline: std::time::Instant,
    ) -> anyhow::Result<super::super::super::router_history::RouterHistoryCommitReceipt> {
        self.router_history_commit(evidence, deadline).await
    }

    pub(super) async fn read_router_learning_impl(
        &self,
        evidence: &super::super::super::traits::RouterLearningEvidence,
        deadline: Instant,
    ) -> Result<super::super::super::traits::RouterLearningRead> {
        self.router_learning_transaction(evidence, None, deadline)
            .await
            .map(|(read, _)| read)
    }

    pub(super) async fn commit_router_learning_impl(
        &self,
        evidence: &super::super::super::traits::RouterLearningEvidence,
        expected_version: i64,
        next: &super::super::super::traits::RouterLearningSnapshot,
        deadline: Instant,
    ) -> Result<super::super::super::traits::RouterLearningCommit> {
        let (read, conflict) = self
            .router_learning_transaction(evidence, Some((expected_version, next.clone())), deadline)
            .await?;
        if conflict {
            Ok(super::super::super::traits::RouterLearningCommit::Conflict)
        } else {
            Ok(super::super::super::traits::RouterLearningCommit::Committed(
                read.snapshot.context("Router committed snapshot missing")?,
            ))
        }
    }

    pub(super) async fn count_rehearsal_hits_impl(
        &self,
        query: &str,
        limit: u8,
        context: &MemoryWriteContext,
        deadline: Instant,
    ) -> Result<u32> {
        self.count_decision_rehearsal(query, limit, context, deadline).await
    }

    pub(super) async fn retrieve_decision_memory_impl(
        &self,
        query: &str,
        limit: u8,
        context: &MemoryWriteContext,
        session_id: Option<&str>,
        deadline: Instant,
    ) -> Result<Vec<super::super::super::traits::DecisionMemoryHit>> {
        self.read_decision_memory(query, limit, context, session_id, deadline)
            .await
    }

    pub(super) async fn retrieve_decision_documents_impl(
        &self,
        query: &str,
        limit: u8,
        principal: &MemoryPrincipal,
        deadline: Instant,
    ) -> Result<Vec<super::super::super::traits::DecisionDocumentHit>> {
        self.read_decision_documents(query, limit, principal, deadline).await
    }

    pub(super) async fn retrieve_decision_session_impl(
        &self,
        principal: &MemoryPrincipal,
        before_event_id: &str,
        limit: u8,
        deadline: Instant,
    ) -> Result<Vec<super::super::super::traits::DecisionSessionHit>> {
        self.read_decision_session(principal, before_event_id, limit, deadline)
            .await
    }

    pub(super) async fn recall_with_context_impl(
        &self,
        query: &str,
        limit: usize,
        session_id: Option<&str>,
        context: Option<&MemoryWriteContext>,
    ) -> Result<Vec<MemoryEntry>> {
        let Some(context) = context.cloned() else {
            return self.recall(query, limit, session_id).await;
        };
        // C03 / V02-R5 (F1): an owner-isolated caller with no usable owner id
        // reaches nothing owned. Decide that here, before the RLS context is
        // applied, so the answer is the empty set the SQLite adapter returns
        // rather than the "requires a trusted owner context" error
        // `apply_rls_context_raw` would raise for a missing owner.
        if Self::isolated_read_without_owner(&context) {
            tracing::warn!("owner-isolated memory recall carries no owner id; returning no rows");
            return Ok(Vec::new());
        }
        let rls_workspace = context.workspace_id.clone().unwrap_or_default();

        // FIX-P0-22 (#3 F3): resolve a full ACL principal (identity_bindings +
        // user_policies) so blocked_patterns and role are populated, then apply
        // the post_filter after the SQL visibility scope (parity with SQLite).
        let principal = self.resolve_principal_from_context(&context).await;

        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let query = query.trim().to_string();
        let sid = session_id.map(str::to_string);
        // D11: the visibility scope is now derived from the resolved `principal`
        // (shared predicate), so the raw context triple is no longer bound into
        // the recall SQL. `sender_id` is still needed for the RLS owner context.
        let sender_id = context.sender_id.clone().or_else(|| {
            if context.channel.is_some() && context.raw_sender.is_some() {
                Some(format!(
                    "anonymous:{}:{}",
                    context.channel.as_deref().unwrap_or("unknown"),
                    context.raw_sender.as_deref().unwrap_or("unknown")
                ))
            } else {
                None
            }
        });
        // Over-fetch so the post_filter has candidates to remove without
        // starving the requested limit.
        let fetch_limit = limit.saturating_mul(3).max(limit);

        // FIX-P3-04: capture the RLS context so the DB-layer owner policy is set
        // before the read (defense-in-depth behind the SQL visibility scope).
        // FIX-P3-04: the RLS owner mirrors the row `owner_id`, which writes set to
        // the effective `sender_id` (see store_with_context_and_metadata). System
        // principals (resolved via the ACL user_id) get the policy bypass.
        let rls_system = super::super::super::principal::is_system_principal(&principal.user_id);
        // C03 / V02-R5: for an owner-isolated caller the RLS owner is the
        // authenticated `owner_id` itself, so the row-level policy and the SQL
        // predicate gate on the same string by construction rather than by the
        // coincidence that these tools also copy the owner into `sender_id`.
        let rls_owner_isolated = context.require_owner_match;
        let rls_owner = if rls_owner_isolated {
            context.owner_id.as_deref()
        } else {
            sender_id.as_deref()
        }
        .filter(|owner| !owner.trim().is_empty())
        .map(str::to_string);

        // D11: render the ACL visibility scope from the shared, dialect-agnostic
        // predicate (single source with SQLite). The fixed parameters are
        // $1=query, $2=session_id, $3=limit, so the scope predicate is rendered
        // with `$N` starting at $4 and its values appended after them. This
        // tightens the Postgres scope to the SQLite canonical truth table,
        // removing the previously over-permissive `visibility IS NULL` /
        // `visibility IN ('workspace', ...)` allow paths.
        let (scope_sql, scope_params) = principal.build_sql_scope_pg(4);
        let scope_values = scope_params_to_strings(scope_params);

        let rows = tokio::task::spawn_blocking(move || -> Result<Vec<MemoryEntry>> {
            let stmt = format!(
                "
                SELECT id, key, content, category, created_at, session_id,
                       (
                         CASE WHEN key ILIKE '%' || $1 || '%' THEN 2.0 ELSE 0.0 END +
                         CASE WHEN content ILIKE '%' || $1 || '%' THEN 1.0 ELSE 0.0 END
                       ) AS score,
                       useful_count, source_event_id
                FROM {qualified_table}
                WHERE ($2::TEXT IS NULL OR session_id = $2)
                  AND ($1 = '' OR key ILIKE '%' || $1 || '%' OR content ILIKE '%' || $1 || '%')
                  AND ({scope_sql})
                ORDER BY score DESC, updated_at DESC
                LIMIT $3
                "
            );

            #[allow(clippy::cast_possible_wrap)]
            let limit_i64 = fetch_limit.max(1) as i64;
            let rows = client.with_client(|client| {
                let mut tx = client.transaction()?;
                Self::apply_rls_context_raw(
                    &mut tx,
                    rls_system,
                    Some(&rls_workspace),
                    rls_owner.as_deref(),
                    rls_owner_isolated,
                )?;
                let mut params: Vec<&(dyn postgres::types::ToSql + Sync)> = vec![&query, &sid, &limit_i64];
                for value in &scope_values {
                    params.push(value);
                }
                let rows = tx.query(&stmt, &params)?;
                tx.commit()?;
                Ok(rows)
            })?;
            rows.iter()
                .map(Self::row_to_entry)
                .collect::<Result<Vec<MemoryEntry>>>()
        })
        .await??;

        let mut visible = super::super::super::principal::post_filter(rows, &principal, |entry| entry.content.as_str());
        visible.truncate(limit.max(1));
        Ok(visible)
    }

    pub(super) async fn recall_with_context_mode_impl(
        &self,
        query: &str,
        limit: usize,
        session_id: Option<&str>,
        context: Option<&MemoryWriteContext>,
        mode: MemoryReadMode,
    ) -> Result<Vec<MemoryEntry>> {
        let context = context.cloned().unwrap_or_default();
        // C03 / V02-R5 defence in depth: an owner-isolated context is enforced
        // whatever mode was requested (parity with the SQLite adapter).
        let mode = if context.require_owner_match {
            MemoryReadMode::Enforce
        } else {
            mode
        };
        let scoped = self
            .recall_with_context(query, limit, session_id, Some(&context))
            .await?;
        let unrestricted = self.recall(query, limit, session_id).await?;
        let would_deny = unrestricted
            .iter()
            .any(|entry| !scoped.iter().any(|allowed| allowed.id == entry.id));
        let selected = match mode {
            MemoryReadMode::Enforce => scoped,
            MemoryReadMode::Observe => unrestricted,
        };
        let principal = self.resolve_principal_from_context(&context).await;
        Self::log_access_best_effort(
            Arc::clone(&self.client),
            self.qualified_access_audit_log_table(),
            principal,
            "search",
            Some(query.to_string()),
            None,
            Some(match mode {
                MemoryReadMode::Enforce => "acl_enforced",
                MemoryReadMode::Observe => "observe_mode",
            }),
            if mode == MemoryReadMode::Observe && would_deny {
                "would_deny"
            } else if selected.is_empty() {
                "no_results"
            } else {
                "allowed"
            },
        )
        .await;
        Ok(selected)
    }

    pub(super) async fn get_impl(&self, key: &str) -> Result<Option<MemoryEntry>> {
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let key = key.to_string();

        tokio::task::spawn_blocking(move || -> Result<Option<MemoryEntry>> {
            let stmt = format!(
                "
                SELECT id, key, content, category, created_at, session_id,
                       NULL::DOUBLE PRECISION AS score,
                       useful_count, source_event_id
                FROM {qualified_table}
                WHERE key = $1
                LIMIT 1
                "
            );

            let row = client.with_client(|client| Ok(client.query_opt(&stmt, &[&key])?))?;
            row.as_ref().map(Self::row_to_entry).transpose()
        })
        .await?
    }

    pub(super) async fn get_with_context_impl(
        &self,
        key: &str,
        context: Option<&MemoryWriteContext>,
    ) -> Result<Option<MemoryEntry>> {
        let context = context.cloned().unwrap_or_default();
        // C03 / V02-R5 (F1): see `recall_with_context` — the keyed read answers
        // "no entry", not an error, when an isolated caller has no owner id.
        if Self::isolated_read_without_owner(&context) {
            tracing::warn!("owner-isolated memory keyed read carries no owner id; returning no entry");
            return Ok(None);
        }
        let rls_workspace = context.workspace_id.clone().unwrap_or_default();
        let principal = self.resolve_principal_from_context(&context).await;
        let sender_id = context.sender_id.clone().or_else(|| {
            if context.channel.is_some() && context.raw_sender.is_some() {
                Some(format!(
                    "anonymous:{}:{}",
                    context.channel.as_deref().unwrap_or("unknown"),
                    context.raw_sender.as_deref().unwrap_or("unknown")
                ))
            } else {
                None
            }
        });
        let rls_system = super::super::super::principal::is_system_principal(&principal.user_id);
        // C03 / V02-R5: see `recall_with_context` — an isolated caller's RLS
        // owner is its authenticated `owner_id`.
        let rls_owner_isolated = context.require_owner_match;
        let rls_owner = if rls_owner_isolated {
            context.owner_id.as_deref()
        } else {
            sender_id.as_deref()
        }
        .filter(|owner| !owner.trim().is_empty())
        .map(str::to_string);
        let (scope_sql, scope_params) = principal.build_sql_scope_pg(2);
        let scope_values = scope_params_to_strings(scope_params);
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let key = key.to_string();
        let principal_for_filter = principal.clone();

        tokio::task::spawn_blocking(move || -> Result<Option<MemoryEntry>> {
            let stmt = format!(
                "SELECT id, key, content, category, created_at, session_id,
                        NULL::DOUBLE PRECISION AS score, useful_count, source_event_id
                   FROM {qualified_table}
                  WHERE key = $1 AND ({scope_sql})
                  LIMIT 1"
            );
            let row = client.with_client(|client| {
                let mut tx = client.transaction()?;
                Self::apply_rls_context_raw(
                    &mut tx,
                    rls_system,
                    Some(&rls_workspace),
                    rls_owner.as_deref(),
                    rls_owner_isolated,
                )?;
                let mut params: Vec<&(dyn postgres::types::ToSql + Sync)> = vec![&key];
                for value in &scope_values {
                    params.push(value);
                }
                let row = tx.query_opt(&stmt, &params)?;
                tx.commit()?;
                Ok(row)
            })?;
            let entry = row.as_ref().map(Self::row_to_entry).transpose()?;
            let mut visible = super::super::super::principal::post_filter(
                entry.into_iter().collect(),
                &principal_for_filter,
                |entry| entry.content.as_str(),
            );
            Ok(visible.pop())
        })
        .await?
    }

    pub(super) async fn get_with_context_mode_impl(
        &self,
        key: &str,
        context: Option<&MemoryWriteContext>,
        mode: MemoryReadMode,
    ) -> Result<Option<MemoryEntry>> {
        let context = context.cloned().unwrap_or_default();
        // C03 / V02-R5: isolation outranks the requested mode.
        let mode = if context.require_owner_match {
            MemoryReadMode::Enforce
        } else {
            mode
        };
        let scoped = self.get_with_context(key, Some(&context)).await?;
        let unrestricted = self.get(key).await?;
        let would_deny = unrestricted.is_some() && scoped.is_none();
        let selected = match mode {
            MemoryReadMode::Enforce => scoped,
            MemoryReadMode::Observe => unrestricted,
        };
        let principal = self.resolve_principal_from_context(&context).await;
        Self::log_access_best_effort(
            Arc::clone(&self.client),
            self.qualified_access_audit_log_table(),
            principal,
            "get",
            None,
            selected
                .as_ref()
                .map(|entry| entry.id.clone())
                .or_else(|| Some(key.to_string())),
            Some(match mode {
                MemoryReadMode::Enforce => "acl_enforced",
                MemoryReadMode::Observe => "observe_mode",
            }),
            if mode == MemoryReadMode::Observe && would_deny {
                "would_deny"
            } else if selected.is_some() {
                "allowed"
            } else {
                "denied"
            },
        )
        .await;
        Ok(selected)
    }

    pub(super) async fn list_impl(
        &self,
        category: Option<&MemoryCategory>,
        session_id: Option<&str>,
    ) -> Result<Vec<MemoryEntry>> {
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let category = category.map(Self::category_to_str);
        let sid = session_id.map(str::to_string);

        tokio::task::spawn_blocking(move || -> Result<Vec<MemoryEntry>> {
            let stmt = format!(
                "
                SELECT id, key, content, category, created_at, session_id,
                       NULL::DOUBLE PRECISION AS score,
                       useful_count, source_event_id
                FROM {qualified_table}
                WHERE ($1::TEXT IS NULL OR category = $1)
                  AND ($2::TEXT IS NULL OR session_id = $2)
                ORDER BY updated_at DESC
                "
            );

            let category_ref = category.as_deref();
            let session_ref = sid.as_deref();
            let rows = client.with_client(|client| Ok(client.query(&stmt, &[&category_ref, &session_ref])?))?;
            rows.iter()
                .map(Self::row_to_entry)
                .collect::<Result<Vec<MemoryEntry>>>()
        })
        .await?
    }

    pub(super) async fn list_owner_ids_impl(
        &self,
        category: &MemoryCategory,
    ) -> Result<Option<std::collections::HashMap<String, Option<String>>>> {
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let category = Self::category_to_str(category);

        tokio::task::spawn_blocking(
            move || -> Result<Option<std::collections::HashMap<String, Option<String>>>> {
                let stmt = format!("SELECT id, owner_id FROM {qualified_table} WHERE category = $1");
                let rows = client.with_client(|client| Ok(client.query(&stmt, &[&category])?))?;
                Ok(Some(
                    rows.iter()
                        .map(|row| (row.get::<_, String>(0), row.get::<_, Option<String>>(1)))
                        .collect(),
                ))
            },
        )
        .await?
    }

    pub(super) async fn forget_impl(&self, key: &str) -> Result<bool> {
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let key = key.to_string();

        tokio::task::spawn_blocking(move || -> Result<bool> {
            let stmt = format!("DELETE FROM {qualified_table} WHERE key = $1");
            let deleted = client.with_client(|client| Ok(client.execute(&stmt, &[&key])?))?;
            Ok(deleted > 0)
        })
        .await?
    }

    pub(super) async fn forget_with_context_impl(
        &self,
        key: &str,
        context: Option<&MemoryWriteContext>,
    ) -> Result<bool> {
        let Some(context) = context.cloned() else {
            return self.forget(key).await;
        };
        // R-B1d D-1: an owner-isolated caller with no usable owner id deletes
        // nothing. Decide that here, before the RLS context is applied — and
        // before any statement runs — so the answer is the "nothing forgotten"
        // the SQLite adapter gives rather than the "requires a trusted owner
        // context" error `apply_rls_context_raw` would raise for a missing
        // owner. Log line: operation only, no key and no content.
        if Self::isolated_read_without_owner(&context) {
            tracing::warn!("owner-isolated memory forget carries no owner id; removing nothing");
            return Ok(false);
        }
        let rls_workspace = context.workspace_id.clone().unwrap_or_default();

        // FIX-P0-22 (#3 F3): resolve the ACL principal and record an access-audit
        // entry for both allowed and denied deletes (parity with SQLite).
        let principal = self.resolve_principal_from_context(&context).await;
        let rls_system = super::super::super::principal::is_system_principal(&principal.user_id);
        // C03 / V02-R5 / R-B1d D-1: for an owner-isolated caller the RLS owner
        // is the authenticated `owner_id` itself, so the row-level policy and
        // the SQL predicate gate on the same string by construction. The
        // non-isolated expression is the historical one, unchanged.
        let rls_owner_isolated = context.require_owner_match;
        let rls_owner = if rls_owner_isolated {
            Self::forget_owner_anchor(&context)
        } else {
            context.sender_id.clone().or_else(|| {
                context
                    .channel
                    .as_ref()
                    .zip(context.raw_sender.as_ref())
                    .map(|(channel, sender)| format!("anonymous:{channel}:{sender}"))
            })
        };

        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let audit_table = self.qualified_access_audit_log_table();
        let key = key.to_string();

        // D11: derive the delete-visibility scope from the shared predicate
        // (single source with SQLite). The fixed parameter is $1=key, so the
        // scope predicate is rendered with `$N` starting at $2 and its values
        // appended after the key. This tightens the Postgres forget scope to the
        // SQLite canonical truth table (removing the over-permissive
        // `visibility IS NULL` / `visibility IN ('workspace', ...)` allow paths)
        // and folds the secret-exclusion into the shared predicate, so an owner
        // can delete its own secrets exactly as on SQLite.
        let (scope_sql, scope_params) = principal.build_sql_scope_pg(2);
        let scope_values = scope_params_to_strings(scope_params);
        // R-B1d D-1: the delete guard, at the next free placeholder after the
        // key and the scope values. See `Self::forget_owner_guard`.
        let owner_guard = Self::forget_owner_guard(&context, scope_values.len() + 2);
        let owner_value = owner_guard
            .bound_owner
            .then(|| Self::forget_owner_anchor(&context))
            .flatten();
        let owner_guard_sql = owner_guard.sql;

        tokio::task::spawn_blocking(move || -> Result<bool> {
            let stmt = format!(
                "
                DELETE FROM {qualified_table}
                WHERE key = $1
                  AND ({scope_sql}){owner_guard_sql}
                "
            );
            let deleted = client.with_client(|client| {
                let mut tx = client.transaction()?;
                Self::apply_rls_context_raw(
                    &mut tx,
                    rls_system,
                    Some(&rls_workspace),
                    rls_owner.as_deref(),
                    rls_owner_isolated,
                )?;
                let mut params: Vec<&(dyn postgres::types::ToSql + Sync)> = vec![&key];
                for value in &scope_values {
                    params.push(value);
                }
                if let Some(owner) = &owner_value {
                    params.push(owner);
                }
                let deleted = tx.execute(&stmt, &params)?;
                tx.commit()?;
                Ok(deleted)
            })?;
            let result = if deleted > 0 { "allowed" } else { "denied" };
            Self::log_access_best_effort_blocking(
                &client,
                &audit_table,
                &principal,
                "forget",
                Some(&key),
                None,
                None,
                result,
            );
            Ok(deleted > 0)
        })
        .await?
    }

    pub(super) async fn count_impl(&self) -> Result<usize> {
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();

        tokio::task::spawn_blocking(move || -> Result<usize> {
            let stmt = format!("SELECT COUNT(*) FROM {qualified_table}");
            let count: i64 = client.with_client(|client| Ok(client.query_one(&stmt, &[])?.get(0)))?;
            let count = usize::try_from(count).context("PostgreSQL returned a negative memory count")?;
            Ok(count)
        })
        .await?
    }
}
