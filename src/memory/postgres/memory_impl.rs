//! The `Memory` trait implementation for `PostgresMemory`.
//!
//! Each trait method forwards to an inherent `<name>_impl` method defined in
//! one of the child modules.
use super::PostgresMemory;
use crate::memory::principal::MemoryWriteContext;
use crate::memory::traits::{
    ChatProfile, CompactionRun, CompactionRunInput, ConversationTurn, DocumentChunkRecord, DocumentIngestInput,
    DocumentRecord, DocumentSearchResult, Memory, MemoryCategory, MemoryDraft, MemoryDraftInput, MemoryEntry,
    MemoryEvent, MemoryEventInput, MemoryLink, MemoryLinkInput, MemoryPrincipal, MemoryReadMode, MemoryStoreMetadata,
    MessageEvent, MessageEventInput, RetrievalTrace, RetrievalTraceInput, SessionContextQuery, SharedContextQuery,
};
use anyhow::Result;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Instant;

mod documents;
mod drafts;
mod events;
mod ingress;
mod recall;
mod sessions;
mod store;

#[async_trait]
impl Memory for PostgresMemory {
    fn name(&self) -> &str {
        "postgres"
    }

    async fn upsert_chat_profile_metadata(
        &self,
        channel: &str,
        chat_id: &str,
        chat_kind: &str,
        title: Option<&str>,
    ) -> Result<()> {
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
    ) -> Result<ChatProfile> {
        self.update_chat_profile_impl(channel, chat_id, chat_kind, purpose, notes, tags, updated_by)
            .await
    }

    async fn get_chat_profile(&self, channel: &str, chat_id: &str) -> Result<Option<ChatProfile>> {
        self.get_chat_profile_impl(channel, chat_id).await
    }

    async fn store(&self, key: &str, content: &str, category: MemoryCategory, session_id: Option<&str>) -> Result<()> {
        self.store_impl(key, content, category, session_id).await
    }

    async fn store_with_context(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
        context: Option<&MemoryWriteContext>,
    ) -> Result<()> {
        self.store_with_context_impl(key, content, category, session_id, context)
            .await
    }

    async fn store_with_metadata(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
        metadata: MemoryStoreMetadata,
    ) -> Result<()> {
        self.store_with_metadata_impl(key, content, category, session_id, metadata)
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
    ) -> Result<()> {
        self.store_with_context_and_metadata_impl(key, content, category, session_id, context, metadata)
            .await
    }

    async fn recall(&self, query: &str, limit: usize, session_id: Option<&str>) -> Result<Vec<MemoryEntry>> {
        self.recall_impl(query, limit, session_id).await
    }

    async fn read_router_history(
        &self,
        evidence: super::super::router_history::RouterHistoryReadEvidence,
        deadline: std::time::Instant,
    ) -> anyhow::Result<super::super::router_history::RouterHistoryRead> {
        self.read_router_history_impl(evidence, deadline).await
    }

    async fn commit_router_history(
        &self,
        evidence: &super::super::router_history::RouterHistoryWriteEvidence,
        deadline: std::time::Instant,
    ) -> anyhow::Result<super::super::router_history::RouterHistoryCommitReceipt> {
        self.commit_router_history_impl(evidence, deadline).await
    }

    async fn read_router_learning(
        &self,
        evidence: &super::super::traits::RouterLearningEvidence,
        deadline: Instant,
    ) -> Result<super::super::traits::RouterLearningRead> {
        self.read_router_learning_impl(evidence, deadline).await
    }

    async fn commit_router_learning(
        &self,
        evidence: &super::super::traits::RouterLearningEvidence,
        expected_version: i64,
        next: &super::super::traits::RouterLearningSnapshot,
        deadline: Instant,
    ) -> Result<super::super::traits::RouterLearningCommit> {
        self.commit_router_learning_impl(evidence, expected_version, next, deadline)
            .await
    }

    async fn count_rehearsal_hits(
        &self,
        query: &str,
        limit: u8,
        context: &MemoryWriteContext,
        deadline: Instant,
    ) -> Result<u32> {
        self.count_rehearsal_hits_impl(query, limit, context, deadline).await
    }

    async fn retrieve_decision_memory(
        &self,
        query: &str,
        limit: u8,
        context: &MemoryWriteContext,
        session_id: Option<&str>,
        deadline: Instant,
    ) -> Result<Vec<super::super::traits::DecisionMemoryHit>> {
        self.retrieve_decision_memory_impl(query, limit, context, session_id, deadline)
            .await
    }

    async fn retrieve_decision_documents(
        &self,
        query: &str,
        limit: u8,
        principal: &MemoryPrincipal,
        deadline: Instant,
    ) -> Result<Vec<super::super::traits::DecisionDocumentHit>> {
        self.retrieve_decision_documents_impl(query, limit, principal, deadline)
            .await
    }

    async fn retrieve_decision_session(
        &self,
        principal: &MemoryPrincipal,
        before_event_id: &str,
        limit: u8,
        deadline: Instant,
    ) -> Result<Vec<super::super::traits::DecisionSessionHit>> {
        self.retrieve_decision_session_impl(principal, before_event_id, limit, deadline)
            .await
    }

    async fn recall_with_context(
        &self,
        query: &str,
        limit: usize,
        session_id: Option<&str>,
        context: Option<&MemoryWriteContext>,
    ) -> Result<Vec<MemoryEntry>> {
        self.recall_with_context_impl(query, limit, session_id, context).await
    }

    async fn recall_with_context_mode(
        &self,
        query: &str,
        limit: usize,
        session_id: Option<&str>,
        context: Option<&MemoryWriteContext>,
        mode: MemoryReadMode,
    ) -> Result<Vec<MemoryEntry>> {
        self.recall_with_context_mode_impl(query, limit, session_id, context, mode)
            .await
    }

    async fn get(&self, key: &str) -> Result<Option<MemoryEntry>> {
        self.get_impl(key).await
    }

    async fn get_with_context(&self, key: &str, context: Option<&MemoryWriteContext>) -> Result<Option<MemoryEntry>> {
        self.get_with_context_impl(key, context).await
    }

    async fn get_with_context_mode(
        &self,
        key: &str,
        context: Option<&MemoryWriteContext>,
        mode: MemoryReadMode,
    ) -> Result<Option<MemoryEntry>> {
        self.get_with_context_mode_impl(key, context, mode).await
    }

    async fn list(&self, category: Option<&MemoryCategory>, session_id: Option<&str>) -> Result<Vec<MemoryEntry>> {
        self.list_impl(category, session_id).await
    }

    async fn list_owner_ids(
        &self,
        category: &MemoryCategory,
    ) -> Result<Option<std::collections::HashMap<String, Option<String>>>> {
        self.list_owner_ids_impl(category).await
    }

    async fn forget(&self, key: &str) -> Result<bool> {
        self.forget_impl(key).await
    }

    async fn forget_with_context(&self, key: &str, context: Option<&MemoryWriteContext>) -> Result<bool> {
        self.forget_with_context_impl(key, context).await
    }

    async fn count(&self) -> Result<usize> {
        self.count_impl().await
    }

    // FIX-P0-19/20 (C5b #2): conversation persistence with owner ACL, mirrored
    // from the SQLite backend so switching to Postgres preserves the same
    // isolation guarantees. Non-system principals only see their own owner_id
    // (legacy NULL / `legacy:<session_key>` rows remain visible during the
    // phased rollout, matching SQLite's `legacy_visible = 1` default).
    #[allow(clippy::too_many_arguments)]
    async fn create_conversation_session(&self, session_key: &str, owner_id: &str) -> Result<()> {
        self.create_conversation_session_impl(session_key, owner_id).await
    }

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
        _agent_partition: Option<&crate::memory::AgentPartition>,
    ) -> Result<()> {
        self.append_conversation_turn_impl(
            session_key,
            channel,
            sender,
            role,
            content,
            timestamp,
            message_id,
            owner_id,
            _agent_partition,
        )
        .await
    }

    async fn project_console_message(&self, event: &MessageEvent) -> Result<()> {
        self.project_console_message_impl(event).await
    }

    async fn list_console_terminal_events(
        &self,
        workspace_id: &str,
        session_key: &str,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<MessageEvent>> {
        self.list_console_terminal_events_impl(workspace_id, session_key, after_id, limit)
            .await
    }

    async fn list_conversation_turns(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ConversationTurn>> {
        self.list_conversation_turns_impl(principal, session_key, limit, offset)
            .await
    }

    async fn list_console_conversation_turns(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ConversationTurn>> {
        self.list_console_conversation_turns_impl(principal, session_key, limit, offset)
            .await
    }

    async fn load_recent_conversation_histories(
        &self,
        principal: &MemoryPrincipal,
        max_turns_per_session: usize,
        max_sessions: usize,
    ) -> Result<std::collections::HashMap<String, Vec<ConversationTurn>>> {
        self.load_recent_conversation_histories_impl(principal, max_turns_per_session, max_sessions)
            .await
    }

    async fn acquire_ingress_lifetime(
        &self,
        workspace_id: &str,
        token: &str,
        deadline: Instant,
    ) -> Result<Arc<dyn crate::memory::ingress_recovery::IngressLifetime>> {
        self.acquire_ingress_lifetime_impl(workspace_id, token, deadline).await
    }

    async fn append_ingress_input(
        &self,
        input: MessageEventInput,
        capsule: crate::memory::ingress_recovery::IngressCapsule,
        lifetime: Arc<dyn crate::memory::ingress_recovery::IngressLifetime>,
        deadline: Instant,
        attestation: Option<crate::memory::ingress_recovery::IngressAttestation>,
    ) -> Result<crate::memory::ingress_recovery::IngressAppendOutcome> {
        self.append_ingress_input_impl(input, capsule, lifetime, deadline, attestation)
            .await
    }

    async fn list_ingress_recovery_candidates(
        &self,
        scope: &crate::memory::ingress_recovery::IngressRecoveryScope,
        current: Arc<dyn crate::memory::ingress_recovery::IngressLifetime>,
        phase: crate::memory::ingress_recovery::IngressRecoveryScan,
        after_id: i64,
        limit: usize,
        deadline: Instant,
    ) -> Result<Vec<crate::memory::ingress_recovery::IngressRecoveryCandidate>> {
        self.list_ingress_recovery_candidates_impl(scope, current, phase, after_id, limit, deadline)
            .await
    }

    async fn read_ingress_event(
        &self,
        scope: &crate::memory::ingress_recovery::IngressRecoveryScope,
        lookup: &crate::memory::ingress_recovery::IngressEventLookup,
        deadline: Instant,
    ) -> Result<Option<MessageEvent>> {
        self.read_ingress_event_impl(scope, lookup, deadline).await
    }

    async fn claim_ingress_recovery(
        &self,
        workspace_id: &str,
        token: &str,
        deadline: Instant,
    ) -> Result<Option<crate::memory::ingress_recovery::IngressRecoveryClaim>> {
        self.claim_ingress_recovery_impl(workspace_id, token, deadline).await
    }

    async fn commit_ingress_recovery(
        &self,
        commit: crate::memory::ingress_recovery::IngressRecoveryCommit,
    ) -> Result<MessageEvent> {
        self.commit_ingress_recovery_impl(commit).await
    }

    async fn append_message_event_until(&self, input: MessageEventInput, deadline: Instant) -> Result<MessageEvent> {
        self.append_message_event_until_impl(input, deadline).await
    }

    async fn project_console_message_until(&self, event: &MessageEvent, deadline: Instant) -> Result<()> {
        self.project_console_message_until_impl(event, deadline).await
    }

    async fn append_message_event(&self, input: MessageEventInput) -> anyhow::Result<MessageEvent> {
        self.append_message_event_impl(input).await
    }

    async fn find_message_event_by_idempotency_key(
        &self,
        workspace_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<MessageEvent>> {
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

    async fn find_owned_message_event_by_idempotency_key(
        &self,
        workspace_id: &str,
        owner_id: &str,
        idempotency_key: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        self.find_owned_message_event_by_idempotency_key_impl(workspace_id, owner_id, idempotency_key)
            .await
    }

    async fn find_owned_message_event(
        &self,
        workspace_id: &str,
        owner_id: &str,
        event_id: &str,
    ) -> Result<Option<MessageEvent>> {
        self.find_owned_message_event_impl(workspace_id, owner_id, event_id)
            .await
    }

    async fn list_owned_message_events_by_type(
        &self,
        workspace_id: &str,
        owner_id: &str,
        event_type: &str,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<MessageEvent>> {
        self.list_owned_message_events_by_type_impl(workspace_id, owner_id, event_type, after_id, limit)
            .await
    }

    async fn list_message_events_since(
        &self,
        principal: &MemoryPrincipal,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<MessageEvent>> {
        self.list_message_events_since_impl(principal, after_id, limit).await
    }

    async fn list_message_events_recent(&self, principal: &MemoryPrincipal, limit: usize) -> Result<Vec<MessageEvent>> {
        self.list_message_events_recent_impl(principal, limit).await
    }

    async fn list_message_events_time_range(
        &self,
        principal: &MemoryPrincipal,
        descendant_workspace_root: Option<&str>,
        start: &str,
        end: &str,
        limit: usize,
    ) -> Result<Vec<MessageEvent>> {
        self.list_message_events_time_range_impl(principal, descendant_workspace_root, start, end, limit)
            .await
    }

    async fn load_recent_shared_context(&self, query: SharedContextQuery) -> Result<Vec<MessageEvent>> {
        self.load_recent_shared_context_impl(query).await
    }

    async fn load_recent_session_context(&self, query: SessionContextQuery) -> Result<Vec<MessageEvent>> {
        self.load_recent_session_context_impl(query).await
    }

    /// The one session-context statement (owner arms included), newest
    /// first; `load_recent_session_context` reads it below `i64::MAX`.
    /// `before_id` binds at the trailing placeholder after every other one.
    async fn load_session_context_before(
        &self,
        query: SessionContextQuery,
        before_id: i64,
    ) -> Result<Vec<MessageEvent>> {
        self.load_session_context_before_impl(query, before_id).await
    }

    async fn append_memory_event(&self, input: MemoryEventInput) -> Result<MemoryEvent> {
        self.append_memory_event_impl(input).await
    }

    async fn list_memory_events_since(
        &self,
        principal: &MemoryPrincipal,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<MemoryEvent>> {
        self.list_memory_events_since_impl(principal, after_id, limit).await
    }

    async fn list_memory_events_recent(&self, principal: &MemoryPrincipal, limit: usize) -> Result<Vec<MemoryEvent>> {
        self.list_memory_events_recent_impl(principal, limit).await
    }

    async fn create_memory_draft(&self, input: MemoryDraftInput) -> Result<MemoryDraft> {
        self.create_memory_draft_impl(input).await
    }

    async fn list_memory_drafts_for_run(
        &self,
        principal: &MemoryPrincipal,
        worker_run_id: &str,
    ) -> Result<Vec<MemoryDraft>> {
        self.list_memory_drafts_for_run_impl(principal, worker_run_id).await
    }

    async fn merge_memory_draft(&self, principal: &MemoryPrincipal, draft_id: &str) -> Result<Option<MemoryDraft>> {
        self.merge_memory_draft_impl(principal, draft_id).await
    }

    async fn reject_memory_draft(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
        reason: Option<&str>,
    ) -> Result<Option<MemoryDraft>> {
        self.reject_memory_draft_impl(principal, draft_id, reason).await
    }

    /// Adds one to `useful_count` for the row with this id.
    ///
    /// Takes no caller context, like `forget` and the SQLite twin, so it runs
    /// in the pool's system session without an owner scope. The only caller
    /// passes ids it read from owner-scoped recall results. The id is a bound
    /// parameter; only the validated table name is formatted into the SQL.
    async fn increment_useful_count(&self, id: &str) -> Result<()> {
        self.increment_useful_count_impl(id).await
    }

    async fn ingest_document(&self, input: DocumentIngestInput) -> Result<DocumentRecord> {
        self.ingest_document_impl(input).await
    }

    async fn search_document_chunks(
        &self,
        principal: &MemoryPrincipal,
        query: &str,
        limit: usize,
    ) -> Result<Vec<DocumentSearchResult>> {
        self.search_document_chunks_impl(principal, query, limit).await
    }

    async fn get_document_chunk(&self, chunk_id: &str) -> Result<Option<DocumentChunkRecord>> {
        self.get_document_chunk_impl(chunk_id).await
    }

    async fn link_memory_source(&self, input: MemoryLinkInput) -> Result<MemoryLink> {
        self.link_memory_source_impl(input).await
    }

    async fn append_retrieval_trace(&self, input: RetrievalTraceInput) -> Result<RetrievalTrace> {
        self.append_retrieval_trace_impl(input).await
    }

    async fn append_compaction_run(&self, input: CompactionRunInput) -> Result<CompactionRun> {
        self.append_compaction_run_impl(input).await
    }

    async fn reindex(&self) -> Result<usize> {
        self.reindex_impl().await
    }

    async fn health_check(&self) -> bool {
        self.health_check_impl().await
    }
}
