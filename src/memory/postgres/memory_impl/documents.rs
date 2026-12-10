//! Postgres `Memory` method bodies: documents group.
use crate::memory::postgres::{POSTGRES_BYTEA_FALLBACK_CANDIDATE_CAP, PostgresMemory};
use crate::memory::{
    traits::{
        CompactionRun, CompactionRunInput, DocumentChunkRecord, DocumentIngestInput, DocumentRecord,
        DocumentSearchResult, MemoryLink, MemoryLinkInput, MemoryPrincipal, RetrievalTrace, RetrievalTraceInput,
    },
    vector,
};
use anyhow::{Context, Result};
use chrono::Utc;
use uuid::Uuid;

impl PostgresMemory {
    pub(super) async fn ingest_document_impl(&self, input: DocumentIngestInput) -> Result<DocumentRecord> {
        let workspace_context = input.workspace_id.trim();
        anyhow::ensure!(
            !workspace_context.is_empty(),
            "PostgreSQL vector isolation requires document workspace_id"
        );
        let owner_context = input
            .owner_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .context("PostgreSQL vector isolation requires document owner_id")?;
        let workspace_context = workspace_context.to_string();
        let owner_context = owner_context.to_string();
        let client = self.client.clone();
        let qualified_documents_table = self.qualified_documents_table.clone();
        let qualified_document_chunks_table = self.qualified_document_chunks_table.clone();
        let qualified_memory_events_table = self.qualified_memory_events_table.clone();
        let embedding_provider = self.embedding_provider_name();
        let embedding_model = self.embedding_model_name();
        let embedding_dimensions = self.embedding_dimensions_i64();
        let raw_chunks: Vec<(usize, Option<String>, String)> = super::super::super::chunker::chunk_markdown(
            &input.content,
            super::super::super::chunker::DOCUMENT_CHUNK_TOKENS,
        )
        .into_iter()
        .map(|chunk| {
            (
                chunk.index,
                chunk.heading.as_ref().map(|heading| heading.to_string()),
                chunk.content,
            )
        })
        .collect();
        let mut prepared_chunks = Vec::with_capacity(raw_chunks.len());
        for (chunk_index, heading, content) in raw_chunks {
            let embedding = self
                .get_or_compute_embedding(&content, Some(&workspace_context), Some(&owner_context), false)
                .await?;
            let embedding_vector = embedding.as_ref().and_then(|embedding| {
                self.pgvector_available
                    .then(|| Self::pgvector_literal(embedding))
                    .flatten()
            });
            let embedding_bytes = embedding.map(|embedding| vector::vec_to_bytes(&embedding));
            prepared_chunks.push((chunk_index, heading, content, embedding_bytes, embedding_vector));
        }
        let pgvector_available = self.pgvector_available;

        tokio::task::spawn_blocking(move || -> Result<DocumentRecord> {
            let now = Utc::now();
            let document_id = input.document_id.unwrap_or_else(|| Uuid::new_v4().to_string());
            let content_sha256 = Self::content_sha256_hex(&input.content);
            let visibility = input.visibility.as_str().to_string();
            let chunk_count = i64::try_from(prepared_chunks.len()).unwrap_or(i64::MAX);
            let insert_document_stmt = format!(
                "
                INSERT INTO {qualified_documents_table} (
                    document_id, workspace_id, owner_id, topic_id, task_id, source_message_event_id,
                    source_kind, source_uri, title, content_sha256, mime_type, visibility,
                    metadata_json, chunk_count, created_at, updated_at
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
                ON CONFLICT (document_id) DO UPDATE SET
                    workspace_id = EXCLUDED.workspace_id,
                    owner_id = EXCLUDED.owner_id,
                    topic_id = EXCLUDED.topic_id,
                    task_id = EXCLUDED.task_id,
                    source_message_event_id = EXCLUDED.source_message_event_id,
                    source_kind = EXCLUDED.source_kind,
                    source_uri = EXCLUDED.source_uri,
                    title = EXCLUDED.title,
                    content_sha256 = EXCLUDED.content_sha256,
                    mime_type = EXCLUDED.mime_type,
                    visibility = EXCLUDED.visibility,
                    metadata_json = EXCLUDED.metadata_json,
                    chunk_count = EXCLUDED.chunk_count,
                    updated_at = EXCLUDED.updated_at
                "
            );
            let delete_chunks_stmt = format!(
                "DELETE FROM {qualified_document_chunks_table} \
                 WHERE document_id = $1 AND workspace_id = $2 AND owner_id = $3"
            );
            let insert_chunk_stmt = format!(
                "
                INSERT INTO {qualified_document_chunks_table} (
                    chunk_id, document_id, workspace_id, owner_id, topic_id, task_id,
                    chunk_index, heading, content, content_sha256, embedding,
                    embedding_provider, embedding_model, embedding_dimensions,
                    visibility, source_anchor, token_estimate, created_at
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
                "
            );
            let insert_event_stmt = format!(
                // C03: the ingested document's own owner is recorded in the
                // column, so a `session`/`private` ingest event is attributed.
                // V02-R6: the turn's scoping keys are bound too, so the event is
                // reachable through the `session`/`agent`/`private` arms of the
                // read predicate instead of carrying unmatchable NULLs.
                "
                INSERT INTO {qualified_memory_events_table} (
                    event_id, workspace_id, owner_id, event_type, subject_table, subject_id,
                    session_key, agent_id, persona_id, visibility, payload_json, created_at
                )
                VALUES ($1, $2, $3, 'document.ingested', 'documents', $4, $5, $6, $7, $8, $9, $10)
                "
            );
            let select_document_stmt = format!(
                "
                SELECT id, document_id, workspace_id, owner_id, topic_id, task_id,
                       source_message_event_id, source_kind, source_uri, title,
                       content_sha256, mime_type, visibility, metadata_json,
                       chunk_count, created_at, updated_at
                FROM {qualified_documents_table}
                WHERE document_id = $1 AND workspace_id = $2 AND owner_id = $3
                LIMIT 1
                "
            );
            client.with_client(|client| {
                let mut tx = client.transaction()?;
                // Every ingest statement is exact on the document's own owner, so the
                // narrowest read scope costs nothing and admits no other owner.
                Self::apply_rls_context_raw(&mut tx, false, Some(&workspace_context), Some(&owner_context), true)?;
                tx.execute(
                    &insert_document_stmt,
                    &[
                        &document_id,
                        &input.workspace_id,
                        &input.owner_id,
                        &input.topic_id,
                        &input.task_id,
                        &input.source_message_event_id,
                        &input.source_kind,
                        &input.source_uri,
                        &input.title,
                        &content_sha256,
                        &input.mime_type,
                        &visibility,
                        &input.metadata_json,
                        &chunk_count,
                        &now,
                        &now,
                    ],
                )?;
                tx.execute(&delete_chunks_stmt, &[&document_id, &workspace_context, &owner_context])?;
                let update_chunk_vector_stmt = if pgvector_available {
                    Some(format!(
                        "UPDATE {qualified_document_chunks_table} SET embedding_vector = $1::text::vector \
                         WHERE chunk_id = $2 AND workspace_id = $3 AND owner_id = $4"
                    ))
                } else {
                    None
                };
                for (chunk_index, heading, content, embedding_bytes, embedding_vector) in prepared_chunks {
                    let chunk_id = format!("{document_id}:chunk:{chunk_index}");
                    let source_anchor = format!("{document_id}#chunk-{chunk_index}");
                    let token_estimate = i64::try_from(content.chars().count().div_ceil(4)).unwrap_or(i64::MAX);
                    let chunk_index = i64::try_from(chunk_index).unwrap_or(i64::MAX);
                    let chunk_hash = Self::content_sha256_hex(&content);
                    let chunk_embedding_provider = embedding_bytes.as_ref().map(|_| embedding_provider.clone());
                    let chunk_embedding_model = embedding_bytes.as_ref().map(|_| embedding_model.clone());
                    let chunk_embedding_dimensions = embedding_bytes.as_ref().map(|_| embedding_dimensions);
                    tx.execute(
                        &insert_chunk_stmt,
                        &[
                            &chunk_id,
                            &document_id,
                            &input.workspace_id,
                            &input.owner_id,
                            &input.topic_id,
                            &input.task_id,
                            &chunk_index,
                            &heading,
                            &content,
                            &chunk_hash,
                            &embedding_bytes,
                            &chunk_embedding_provider,
                            &chunk_embedding_model,
                            &chunk_embedding_dimensions,
                            &visibility,
                            &source_anchor,
                            &token_estimate,
                            &now,
                        ],
                    )?;
                    if let (Some(stmt), Some(embedding_vector)) =
                        (update_chunk_vector_stmt.as_ref(), embedding_vector.as_ref())
                    {
                        tx.execute(stmt, &[embedding_vector, &chunk_id, &workspace_context, &owner_context])?;
                    }
                }
                let payload_json = serde_json::json!({
                    "owner_id": input.owner_id,
                    "topic_id": input.topic_id,
                    "task_id": input.task_id,
                    "source_message_event_id": input.source_message_event_id,
                    "chunk_count": chunk_count,
                    "content_sha256": content_sha256
                })
                .to_string();
                tx.execute(
                    &insert_event_stmt,
                    &[
                        &Uuid::new_v4().to_string(),
                        &input.workspace_id,
                        &input.owner_id,
                        &document_id,
                        &input.session_key,
                        &input.agent_id,
                        &input.persona_id,
                        &visibility,
                        &payload_json,
                        &Utc::now(),
                    ],
                )?;
                let row = tx.query_one(
                    &select_document_stmt,
                    &[&document_id, &workspace_context, &owner_context],
                )?;
                let document = Self::row_to_document(&row)?;
                tx.commit()?;
                Ok(document)
            })
        })
        .await?
    }

    pub(super) async fn search_document_chunks_impl(
        &self,
        principal: &MemoryPrincipal,
        query: &str,
        limit: usize,
    ) -> Result<Vec<DocumentSearchResult>> {
        let client = self.client.clone();
        let qualified_documents_table = self.qualified_documents_table.clone();
        let qualified_document_chunks_table = self.qualified_document_chunks_table.clone();
        let principal = principal.clone();
        let query = query.trim().to_string();
        let owner_id = if principal.require_owner_match {
            // V02-R8: a blank `owner_id` is not an owner. Taking it verbatim
            // would bind whitespace as the caller's identity, here and in the
            // RLS context below; `document_owner_for_principal` applies the
            // shared blank rule and yields `None`, which the statements read as
            // "admit nothing".
            Self::document_owner_for_principal(&principal)
        } else {
            principal
                .owner_id
                .clone()
                .or_else(|| Self::document_owner_for_principal(&principal))
        };
        // V02-R8: empty for every non-isolated principal, so all three
        // statements below stay byte-identical for them.
        let visibility_guard = Self::document_visibility_guard(&principal);
        // The decision `isolated_read_without_owner` takes for the keyed reads,
        // applied to the same blank rule here: an owner-isolated caller with no
        // usable owner id answers empty rather than erroring.
        // `apply_rls_context_raw` below rejects a non-system read that carries
        // no owner, so without this the chunk search would return an error
        // where the SQLite adapter returns no rows. A non-isolated principal is
        // never short-circuited.
        if principal.require_owner_match && owner_id.is_none() {
            tracing::warn!(
                operation = "search_document_chunks",
                "owner-isolated document search carries no owner id; returning no rows"
            );
            return Ok(Vec::new());
        }
        let rls_system = Self::is_system_principal(&principal);
        let rls_owner_isolated = principal.require_owner_match;
        let rls_workspace = principal.workspace_id.trim().to_string();
        let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let query_embedding = self
            .get_or_compute_embedding(&query, Some(&rls_workspace), owner_id.as_deref(), rls_system)
            .await?;
        let embedding_provider = self.embedding_provider_name();
        let embedding_model = self.embedding_model_name();
        let embedding_dimensions = self.embedder.dimensions();
        let embedding_dimensions_i64 = self.embedding_dimensions_i64();
        let vector_weight = self.vector_weight;
        let keyword_weight = self.keyword_weight;
        let pgvector_available = self.pgvector_available;
        let query_vector = query_embedding
            .as_ref()
            .and_then(|embedding| Self::pgvector_literal(embedding));

        tokio::task::spawn_blocking(move || -> Result<Vec<DocumentSearchResult>> {
            let stmt = format!(
                "
                SELECT c.id, c.chunk_id, c.document_id, c.workspace_id, c.owner_id, c.topic_id, c.task_id,
                       c.chunk_index, c.heading, c.content, c.content_sha256, c.source_anchor,
                       c.token_estimate, c.created_at,
                       ts_rank_cd(to_tsvector('simple', c.content), plainto_tsquery('simple', $1)) AS score,
                       d.source_kind AS source_kind, d.source_message_event_id AS source_message_event_id
                FROM {qualified_document_chunks_table} c
                JOIN {qualified_documents_table} d ON d.document_id = c.document_id
                WHERE c.workspace_id = $2
                  AND (
                      d.visibility IN ('global', 'workspace'){visibility_guard}
                      OR ($3::TEXT IS NOT NULL AND c.owner_id = $3)
                  )
                  AND (
                      to_tsvector('simple', c.content) @@ plainto_tsquery('simple', $1)
                      OR c.content ILIKE '%' || $1 || '%'
                      OR c.heading ILIKE '%' || $1 || '%'
                  )
                ORDER BY score DESC, c.id ASC
                LIMIT $4
                "
            );
            let rows = client.with_client(|client| {
                let mut tx = client.transaction()?;
                Self::apply_rls_context_raw(
                    &mut tx,
                    rls_system,
                    Some(&rls_workspace),
                    owner_id.as_deref(),
                    rls_owner_isolated,
                )?;
                let rows = tx.query(&stmt, &[&query, &principal.workspace_id, &owner_id, &limit_i64])?;
                tx.commit()?;
                Ok(rows)
            })?;
            let mut by_chunk = std::collections::HashMap::<String, DocumentSearchResult>::new();
            for row in &rows {
                let mut result = {
                    let chunk = Self::row_to_document_chunk(row)?;
                    let score: f32 = row.try_get::<_, f32>(14).unwrap_or(0.0);
                    let source_kind: Option<String> = row.try_get::<_, Option<String>>(15).unwrap_or(None);
                    let source_message_event_id: Option<String> = row.try_get::<_, Option<String>>(16)?;
                    DocumentSearchResult {
                        chunk,
                        score,
                        source_kind,
                        source_message_event_id,
                        project_id: None,
                    }
                };
                result.score *= keyword_weight;
                by_chunk.insert(result.chunk.chunk_id.clone(), result);
            }

            if let Some(query_embedding) = query_embedding {
                if pgvector_available {
                    if let Some(query_vector) = query_vector.as_ref() {
                        let vector_stmt = format!(
                            "
                            SELECT c.id, c.chunk_id, c.document_id, c.workspace_id, c.owner_id, c.topic_id, c.task_id,
                                   c.chunk_index, c.heading, c.content, c.content_sha256, c.source_anchor,
                                   c.token_estimate, c.created_at,
                                   (1.0 - (c.embedding_vector <=> $1::text::vector))::REAL AS score,
                                   d.source_kind AS source_kind, d.source_message_event_id AS source_message_event_id
                            FROM {qualified_document_chunks_table} c
                            JOIN {qualified_documents_table} d ON d.document_id = c.document_id
                            WHERE c.embedding_vector IS NOT NULL
                              AND c.embedding_provider = $2
                              AND c.embedding_model = $3
                              AND c.embedding_dimensions = $4
                              AND c.workspace_id = $5
                              AND (
                                  d.visibility IN ('global', 'workspace'){visibility_guard}
                                  OR ($6::TEXT IS NOT NULL AND c.owner_id = $6)
                              )
                            ORDER BY c.embedding_vector <=> $1::text::vector
                            LIMIT $7
                            "
                        );
                        let candidate_limit = limit_i64.saturating_mul(4).max(limit_i64);
                        let rows = client.with_client(|client| {
                            let mut tx = client.transaction()?;
                            Self::apply_rls_context_raw(
                                &mut tx,
                                rls_system,
                                Some(&rls_workspace),
                                owner_id.as_deref(),
                                rls_owner_isolated,
                            )?;
                            let rows = tx.query(
                                &vector_stmt,
                                &[
                                    query_vector,
                                    &embedding_provider,
                                    &embedding_model,
                                    &embedding_dimensions_i64,
                                    &principal.workspace_id,
                                    &owner_id,
                                    &candidate_limit,
                                ],
                            )?;
                            tx.commit()?;
                            Ok(rows)
                        })?;
                        for row in &rows {
                            let score = row.try_get::<_, f32>(14).unwrap_or(0.0) * vector_weight;
                            if score <= 0.0 {
                                continue;
                            }
                            let chunk = Self::row_to_document_chunk(row)?;
                            let source_kind: Option<String> = row.try_get::<_, Option<String>>(15).unwrap_or(None);
                            let source_message_event_id: Option<String> = row.try_get::<_, Option<String>>(16)?;
                            by_chunk
                                .entry(chunk.chunk_id.clone())
                                .and_modify(|existing| {
                                    existing.score += score;
                                })
                                .or_insert(DocumentSearchResult {
                                    chunk,
                                    score,
                                    source_kind,
                                    source_message_event_id,
                                    project_id: None,
                                });
                        }
                    }
                } else {
                    // FIX-P2-03: BYTEA document-chunk fallback (no pgvector). As with
                    // the memory-entry fallback above, SQL cannot order by vector
                    // distance, so candidates are bounded by a pure anti-DoS safety
                    // cap (after the workspace/visibility/owner WHERE filter) and
                    // re-ranked in-process by cosine similarity. The cap is not a
                    // relevance filter; `ORDER BY c.id` keeps the (cap-only)
                    // truncation deterministic without faking similarity. Known
                    // degradation tradeoff of running without pgvector.
                    let candidate_limit = POSTGRES_BYTEA_FALLBACK_CANDIDATE_CAP;
                    let vector_stmt = format!(
                        "
                        SELECT c.id, c.chunk_id, c.document_id, c.workspace_id, c.owner_id, c.topic_id, c.task_id,
                               c.chunk_index, c.heading, c.content, c.content_sha256, c.source_anchor,
                               c.token_estimate, c.created_at, c.embedding, d.source_kind AS source_kind, d.source_message_event_id AS source_message_event_id
                        FROM {qualified_document_chunks_table} c
                        JOIN {qualified_documents_table} d ON d.document_id = c.document_id
                        WHERE c.embedding IS NOT NULL
                          AND c.embedding_provider = $1
                          AND c.embedding_model = $2
                          AND c.embedding_dimensions = $3
                          AND c.workspace_id = $4
                          AND (
                              d.visibility IN ('global', 'workspace'){visibility_guard}
                              OR ($5::TEXT IS NOT NULL AND c.owner_id = $5)
                          )
                        ORDER BY c.id
                        LIMIT $6
                        "
                    );
                    let rows = client.with_client(|client| {
                        let mut tx = client.transaction()?;
                        Self::apply_rls_context_raw(
                            &mut tx,
                            rls_system,
                            Some(&rls_workspace),
                            owner_id.as_deref(),
                            rls_owner_isolated,
                        )?;
                        let rows = tx.query(
                            &vector_stmt,
                            &[
                                &embedding_provider,
                                &embedding_model,
                                &embedding_dimensions_i64,
                                &principal.workspace_id,
                                &owner_id,
                                &candidate_limit,
                            ],
                        )?;
                        tx.commit()?;
                        Ok(rows)
                    })?;
                    for row in &rows {
                        let embedding_blob: Vec<u8> = row.get(14);
                        let embedding = vector::bytes_to_vec(&embedding_blob);
                        if embedding.len() != embedding_dimensions {
                            tracing::debug!(
                                chunk_id = %crate::agent::diagnostics::text_class(&row.get::<_, String>(1)),
                                expected_dimensions = embedding_dimensions,
                                actual_dimensions = embedding.len(),
                                "Skipping stale Postgres document chunk embedding with mismatched dimensions"
                            );
                            continue;
                        }
                        let score = vector::cosine_similarity(&query_embedding, &embedding) * vector_weight;
                        if score <= 0.0 {
                            continue;
                        }
                        let chunk = Self::row_to_document_chunk(row)?;
                        let source_kind: Option<String> = row.try_get::<_, Option<String>>(15).unwrap_or(None);
                        let source_message_event_id: Option<String> = row.try_get::<_, Option<String>>(16)?;
                        by_chunk
                            .entry(chunk.chunk_id.clone())
                            .and_modify(|existing| {
                                existing.score += score;
                            })
                            .or_insert(DocumentSearchResult {
                                chunk,
                                score,
                                source_kind,
                                source_message_event_id,
                                project_id: None,
                            });
                    }
                }
            }

            let mut results: Vec<DocumentSearchResult> = by_chunk.into_values().collect();
            results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
            results.truncate(limit.max(1));
            Ok(results)
        })
        .await?
    }

    pub(super) async fn get_document_chunk_impl(&self, chunk_id: &str) -> Result<Option<DocumentChunkRecord>> {
        let client = self.client.clone();
        let qualified_document_chunks_table = self.qualified_document_chunks_table.clone();
        let chunk_id = chunk_id.to_string();

        tokio::task::spawn_blocking(move || -> Result<Option<DocumentChunkRecord>> {
            let stmt = format!(
                "
                SELECT id, chunk_id, document_id, workspace_id, owner_id, topic_id, task_id,
                       chunk_index, heading, content, content_sha256, source_anchor,
                       token_estimate, created_at
                FROM {qualified_document_chunks_table}
                WHERE chunk_id = $1
                LIMIT 1
                "
            );
            let row = client.with_client(|client| Ok(client.query_opt(&stmt, &[&chunk_id])?))?;
            row.as_ref().map(Self::row_to_document_chunk).transpose()
        })
        .await?
    }

    pub(super) async fn link_memory_source_impl(&self, input: MemoryLinkInput) -> Result<MemoryLink> {
        let client = self.client.clone();
        let qualified_memory_links_table = self.qualified_memory_links_table.clone();
        let link_id = input.link_id.unwrap_or_else(|| Uuid::new_v4().to_string());

        tokio::task::spawn_blocking(move || -> Result<MemoryLink> {
            let now = Utc::now();
            let insert_stmt = format!(
                "
                INSERT INTO {qualified_memory_links_table} (
                    link_id, workspace_id, owner_id, memory_key, memory_event_id,
                    message_event_id, document_id, chunk_id, link_type, payload_json, created_at
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                ON CONFLICT (link_id) DO NOTHING
                "
            );
            let select_stmt = format!(
                "
                SELECT id, link_id, workspace_id, owner_id, memory_key, memory_event_id,
                       message_event_id, document_id, chunk_id, link_type, payload_json, created_at
                FROM {qualified_memory_links_table}
                WHERE link_id = $1
                LIMIT 1
                "
            );
            client.with_client(|client| {
                client.execute(
                    &insert_stmt,
                    &[
                        &link_id,
                        &input.workspace_id,
                        &input.owner_id,
                        &input.memory_key,
                        &input.memory_event_id,
                        &input.message_event_id,
                        &input.document_id,
                        &input.chunk_id,
                        &input.link_type,
                        &input.payload_json,
                        &now,
                    ],
                )?;
                let row = client.query_one(&select_stmt, &[&link_id])?;
                Self::row_to_memory_link(&row)
            })
        })
        .await?
    }

    pub(super) async fn append_retrieval_trace_impl(&self, input: RetrievalTraceInput) -> Result<RetrievalTrace> {
        let client = self.client.clone();
        let qualified_retrieval_traces_table = self.qualified_retrieval_traces_table.clone();
        let trace_id = input.trace_id.unwrap_or_else(|| Uuid::new_v4().to_string());

        tokio::task::spawn_blocking(move || -> Result<RetrievalTrace> {
            let now = Utc::now();
            let candidate_count = i64::try_from(input.candidate_count).unwrap_or(i64::MAX);
            let selected_count = i64::try_from(input.selected_count).unwrap_or(i64::MAX);
            let dropped_count = i64::try_from(input.dropped_count).unwrap_or(i64::MAX);
            let budget_tokens = input
                .budget_tokens
                .map(|value| i64::try_from(value).unwrap_or(i64::MAX));
            let insert_stmt = format!(
                "
                INSERT INTO {qualified_retrieval_traces_table} (
                    trace_id, workspace_id, owner_id, session_key, agent_id, persona_id,
                    source, query, candidate_count, selected_count, dropped_count,
                    budget_tokens, selected_json, dropped_json, payload_json, created_at
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
                ON CONFLICT (trace_id) DO UPDATE SET
                    workspace_id = EXCLUDED.workspace_id,
                    owner_id = EXCLUDED.owner_id,
                    session_key = EXCLUDED.session_key,
                    agent_id = EXCLUDED.agent_id,
                    persona_id = EXCLUDED.persona_id,
                    source = EXCLUDED.source,
                    query = EXCLUDED.query,
                    candidate_count = EXCLUDED.candidate_count,
                    selected_count = EXCLUDED.selected_count,
                    dropped_count = EXCLUDED.dropped_count,
                    budget_tokens = EXCLUDED.budget_tokens,
                    selected_json = EXCLUDED.selected_json,
                    dropped_json = EXCLUDED.dropped_json,
                    payload_json = EXCLUDED.payload_json
                "
            );
            let select_stmt = format!(
                "
                SELECT id, trace_id, workspace_id, owner_id, session_key, agent_id,
                       persona_id, source, query, candidate_count, selected_count,
                       dropped_count, budget_tokens, selected_json, dropped_json,
                       payload_json, created_at
                FROM {qualified_retrieval_traces_table}
                WHERE trace_id = $1
                LIMIT 1
                "
            );
            client.with_client(|client| {
                client.execute(
                    &insert_stmt,
                    &[
                        &trace_id,
                        &input.workspace_id,
                        &input.owner_id,
                        &input.session_key,
                        &input.agent_id,
                        &input.persona_id,
                        &input.source,
                        &input.query,
                        &candidate_count,
                        &selected_count,
                        &dropped_count,
                        &budget_tokens,
                        &input.selected_json,
                        &input.dropped_json,
                        &input.payload_json,
                        &now,
                    ],
                )?;
                let row = client.query_one(&select_stmt, &[&trace_id])?;
                Self::row_to_retrieval_trace(&row)
            })
        })
        .await?
    }

    pub(super) async fn append_compaction_run_impl(&self, input: CompactionRunInput) -> Result<CompactionRun> {
        input.validate_source_event_provenance()?;
        let client = self.client.clone();
        let qualified_compaction_runs_table = self.qualified_compaction_runs_table.clone();
        let run_id = input.run_id.unwrap_or_else(|| Uuid::new_v4().to_string());

        tokio::task::spawn_blocking(move || -> Result<CompactionRun> {
            let now = Utc::now();
            let source_message_count = i64::try_from(input.source_message_count).unwrap_or(i64::MAX);
            let source_token_estimate = i64::try_from(input.source_token_estimate).unwrap_or(i64::MAX);
            let insert_stmt = format!(
                "
                INSERT INTO {qualified_compaction_runs_table} (
                    run_id, workspace_id, owner_id, session_key, agent_id, persona_id,
                    trigger, mode, source_message_count, source_token_estimate,
                    summary, summary_memory_key, source_event_ids_json,
                    source_event_range_json, source_document_refs_json,
                    fidelity_status, payload_json, created_at
                )
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18)
                ON CONFLICT (run_id) DO UPDATE SET
                    workspace_id = EXCLUDED.workspace_id,
                    owner_id = EXCLUDED.owner_id,
                    session_key = EXCLUDED.session_key,
                    agent_id = EXCLUDED.agent_id,
                    persona_id = EXCLUDED.persona_id,
                    trigger = EXCLUDED.trigger,
                    mode = EXCLUDED.mode,
                    source_message_count = EXCLUDED.source_message_count,
                    source_token_estimate = EXCLUDED.source_token_estimate,
                    summary = EXCLUDED.summary,
                    summary_memory_key = EXCLUDED.summary_memory_key,
                    source_event_ids_json = EXCLUDED.source_event_ids_json,
                    source_event_range_json = EXCLUDED.source_event_range_json,
                    source_document_refs_json = EXCLUDED.source_document_refs_json,
                    fidelity_status = EXCLUDED.fidelity_status,
                    payload_json = EXCLUDED.payload_json
                "
            );
            let select_stmt = format!(
                "
                SELECT id, run_id, workspace_id, owner_id, session_key, agent_id,
                       persona_id, trigger, mode, source_message_count,
                       source_token_estimate, summary, summary_memory_key,
                       source_event_ids_json, source_event_range_json,
                       source_document_refs_json, fidelity_status, payload_json,
                       created_at
                FROM {qualified_compaction_runs_table}
                WHERE run_id = $1
                LIMIT 1
                "
            );
            client.with_client(|client| {
                client.execute(
                    &insert_stmt,
                    &[
                        &run_id,
                        &input.workspace_id,
                        &input.owner_id,
                        &input.session_key,
                        &input.agent_id,
                        &input.persona_id,
                        &input.trigger,
                        &input.mode,
                        &source_message_count,
                        &source_token_estimate,
                        &input.summary,
                        &input.summary_memory_key,
                        &input.source_event_ids_json,
                        &input.source_event_range_json,
                        &input.source_document_refs_json,
                        &input.fidelity_status,
                        &input.payload_json,
                        &now,
                    ],
                )?;
                let row = client.query_one(&select_stmt, &[&run_id])?;
                Self::row_to_compaction_run(&row)
            })
        })
        .await?
    }

    pub(super) async fn reindex_impl(&self) -> Result<usize> {
        if self.embedder.dimensions() == 0 {
            return Ok(0);
        }

        let provider_name = self.embedding_provider_name();
        let model_name = self.embedding_model_name();
        let dimensions = self.embedding_dimensions_i64();
        let client = self.client.clone();
        let qualified_table = self.qualified_table.clone();
        let entries: Vec<(String, String)> = tokio::task::spawn_blocking(move || -> Result<Vec<(String, String)>> {
            let stmt = format!(
                "
                SELECT id, content
                FROM {qualified_table}
                WHERE category NOT IN ('daily', 'conversation')
                  AND (
                      embedding IS NULL
                      OR embedding_provider IS NULL
                      OR embedding_model IS NULL
                      OR embedding_dimensions IS NULL
                      OR embedding_provider != $1
                      OR embedding_model != $2
                      OR embedding_dimensions != $3
                  )
                "
            );
            client.with_client(|client| {
                let rows = client.query(&stmt, &[&provider_name, &model_name, &dimensions])?;
                Ok(rows
                    .iter()
                    .map(|row| (row.get::<_, String>(0), row.get::<_, String>(1)))
                    .collect())
            })
        })
        .await??;

        let mut count = 0usize;
        for (id, content) in entries {
            if let Some(embedding) = self.get_or_compute_embedding(&content, None, None, true).await? {
                let embedding_bytes = vector::vec_to_bytes(&embedding);
                let embedding_vector = self
                    .pgvector_available
                    .then(|| Self::pgvector_literal(&embedding))
                    .flatten();
                let provider_name = self.embedding_provider_name();
                let model_name = self.embedding_model_name();
                let dimensions = self.embedding_dimensions_i64();
                let client = self.client.clone();
                let qualified_table = self.qualified_table.clone();
                let pgvector_available = self.pgvector_available;
                tokio::task::spawn_blocking(move || -> Result<()> {
                    let stmt = format!(
                        "
                        UPDATE {qualified_table}
                        SET embedding = $1,
                            embedding_provider = $2,
                            embedding_model = $3,
                            embedding_dimensions = $4
                        WHERE id = $5
                        "
                    );
                    client.with_client(|client| {
                        client.execute(
                            &stmt,
                            &[&embedding_bytes, &provider_name, &model_name, &dimensions, &id],
                        )?;
                        if pgvector_available {
                            let vector_stmt = format!(
                                "UPDATE {qualified_table} SET embedding_vector = $1::text::vector WHERE id = $2"
                            );
                            if let Some(embedding_vector) = embedding_vector.as_ref() {
                                client.execute(&vector_stmt, &[embedding_vector, &id])?;
                            }
                        }
                        Ok(())
                    })
                })
                .await??;
                count += 1;
            }
        }

        let provider_name = self.embedding_provider_name();
        let model_name = self.embedding_model_name();
        let dimensions = self.embedding_dimensions_i64();
        let client = self.client.clone();
        let qualified_document_chunks_table = self.qualified_document_chunks_table.clone();
        let chunks: Vec<(String, String)> = tokio::task::spawn_blocking(move || -> Result<Vec<(String, String)>> {
            let stmt = format!(
                "
                SELECT chunk_id, content
                FROM {qualified_document_chunks_table}
                WHERE embedding IS NULL
                   OR embedding_provider IS NULL
                   OR embedding_model IS NULL
                   OR embedding_dimensions IS NULL
                   OR embedding_provider != $1
                   OR embedding_model != $2
                   OR embedding_dimensions != $3
                "
            );
            client.with_client(|client| {
                let rows = client.query(&stmt, &[&provider_name, &model_name, &dimensions])?;
                Ok(rows
                    .iter()
                    .map(|row| (row.get::<_, String>(0), row.get::<_, String>(1)))
                    .collect())
            })
        })
        .await??;

        for (chunk_id, content) in chunks {
            if let Some(embedding) = self.get_or_compute_embedding(&content, None, None, true).await? {
                let embedding_bytes = vector::vec_to_bytes(&embedding);
                let embedding_vector = self
                    .pgvector_available
                    .then(|| Self::pgvector_literal(&embedding))
                    .flatten();
                let provider_name = self.embedding_provider_name();
                let model_name = self.embedding_model_name();
                let dimensions = self.embedding_dimensions_i64();
                let client = self.client.clone();
                let qualified_document_chunks_table = self.qualified_document_chunks_table.clone();
                let pgvector_available = self.pgvector_available;
                tokio::task::spawn_blocking(move || -> Result<()> {
                    let stmt = format!(
                        "
                        UPDATE {qualified_document_chunks_table}
                        SET embedding = $1,
                            embedding_provider = $2,
                            embedding_model = $3,
                            embedding_dimensions = $4
                        WHERE chunk_id = $5
                        "
                    );
                    client.with_client(|client| {
                        client.execute(
                            &stmt,
                            &[&embedding_bytes, &provider_name, &model_name, &dimensions, &chunk_id],
                        )?;
                        if pgvector_available {
                            let vector_stmt = format!(
                                "UPDATE {qualified_document_chunks_table} SET embedding_vector = $1::text::vector WHERE chunk_id = $2"
                            );
                            if let Some(embedding_vector) = embedding_vector.as_ref() {
                                client.execute(&vector_stmt, &[embedding_vector, &chunk_id])?;
                            }
                        }
                        Ok(())
                    })
                })
                .await??;
                count += 1;
            }
        }

        Ok(count)
    }

    pub(super) async fn health_check_impl(&self) -> bool {
        let client = self.client.clone();
        tokio::task::spawn_blocking(move || client.with_client(|client| Ok(client.simple_query("SELECT 1").is_ok())))
            .await
            .unwrap_or(Ok(false))
            .unwrap_or(false)
    }
}
