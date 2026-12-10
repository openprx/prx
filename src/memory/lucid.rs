//! Hybrid local-SQLite + external Lucid CLI context memory backend.

use super::sqlite::SqliteMemory;
use super::traits::{
    CompactionRun, CompactionRunInput, DecisionMemoryHit, DocumentChunkRecord, DocumentIngestInput, DocumentRecord,
    DocumentSearchResult, Memory, MemoryCategory, MemoryEntry, MemoryEvent, MemoryEventInput, MemoryLink,
    MemoryLinkInput, MemoryPrincipal, MessageEvent, MessageEventInput, RetrievalTrace, RetrievalTraceInput,
    SessionContextQuery, SharedContextQuery, TranscriptHit,
};
use chrono::Local;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::time::timeout;
use tracing::debug as log_lucid_debug;

type AnyResult<T> = anyhow::Result<T>;
type EntryList = Vec<MemoryEntry>;

const FALLBACK_CLI_EXECUTABLE: &str = "lucid";
const LUCID_BACKEND_ID: &str = "lucid";
const FALLBACK_CONTEXT_BUDGET: usize = 200;
const MIN_RECALL_BUDGET_MS: u64 = 20;
const MIN_STORE_BUDGET_MS: u64 = 50;
const MIN_COOLDOWN_WINDOW_MS: u64 = 100;

mod definitions {
    use super::{Duration, Instant, Mutex, PathBuf, SqliteMemory};

    /// Wraps an authoritative [`SqliteMemory`] store with best-effort external Lucid CLI sync/recall.
    pub struct LucidBridgeStore {
        pub(super) sqlite_store: SqliteMemory,
        pub(super) cli_program: String,
        pub(super) context_token_cap: usize,
        pub(super) project_root: PathBuf,
        pub(super) query_deadline_span: Duration,
        pub(super) mirror_deadline_span: Duration,
        pub(super) short_circuit_hits: usize,
        pub(super) backoff_window: Duration,
        pub(super) recent_fault_stamp: Mutex<Option<Instant>>,
    }
}

pub use definitions::LucidBridgeStore as LucidMemory;

impl definitions::LucidBridgeStore {
    #[allow(clippy::use_self)]
    pub fn r#new(workspace_root: &Path, sqlite_store: SqliteMemory, cfg: &crate::config::MemoryConfig) -> Self {
        let cli_program = cfg
            .lucid_cmd
            .as_deref()
            .map(str::trim)
            .filter(|val| !val.is_empty())
            .unwrap_or(FALLBACK_CLI_EXECUTABLE)
            .to_owned();

        let context_token_cap = match cfg.lucid_budget {
            Some(raw_budget) if raw_budget > 0 => raw_budget as usize,
            _ => FALLBACK_CONTEXT_BUDGET,
        };

        definitions::LucidBridgeStore {
            sqlite_store,
            cli_program,
            context_token_cap,
            project_root: workspace_root.to_path_buf(),
            query_deadline_span: Duration::from_millis(cfg.lucid_recall_timeout_ms.max(MIN_RECALL_BUDGET_MS)),
            mirror_deadline_span: Duration::from_millis(cfg.lucid_store_timeout_ms.max(MIN_STORE_BUDGET_MS)),
            short_circuit_hits: cfg.lucid_local_hit_threshold.max(1),
            backoff_window: Duration::from_millis(cfg.lucid_failure_cooldown_ms.max(MIN_COOLDOWN_WINDOW_MS)),
            recent_fault_stamp: Mutex::new(None),
        }
    }

    #[cfg(all(test, not(doc)))]
    #[allow(clippy::use_self)]
    fn configured_for_test(
        project_root: &Path,
        sqlite_store: SqliteMemory,
        cli_program: String,
        tuning: (usize, usize, Duration, Duration, Duration),
    ) -> definitions::LucidBridgeStore {
        let (context_token_cap, short_circuit_hits, query_deadline_span, mirror_deadline_span, backoff_window) = tuning;
        definitions::LucidBridgeStore {
            sqlite_store,
            cli_program,
            context_token_cap,
            project_root: project_root.to_path_buf(),
            query_deadline_span,
            mirror_deadline_span,
            short_circuit_hits: short_circuit_hits.max(1),
            backoff_window,
            recent_fault_stamp: Mutex::new(None),
        }
    }

    fn cooldown_active(&self) -> bool {
        self.recent_fault_stamp
            .lock()
            .is_some_and(|recorded_at| recorded_at.elapsed() < self.backoff_window)
    }

    fn record_failure_timestamp(&self) {
        *self.recent_fault_stamp.lock() = Option::Some(Instant::now());
    }

    fn reset_cooldown(&self) {
        *self.recent_fault_stamp.lock() = Option::None;
    }

    const fn category_to_lucid_kind(cat: &MemoryCategory) -> &'static str {
        use MemoryCategory as Cat;
        match *cat {
            Cat::Core => "decision",
            Cat::Daily => "context",
            Cat::Conversation => "conversation",
            Cat::Custom(_) => "learning",
        }
    }

    fn lucid_kind_to_category(raw_tag: &str) -> MemoryCategory {
        use MemoryCategory as Cat;
        let lower_tag = raw_tag.to_ascii_lowercase();
        if lower_tag.contains("visual") {
            return Cat::Custom(String::from("visual"));
        }
        match lower_tag.as_str() {
            "decision" | "learning" | "solution" => Cat::Core,
            "context" | "conversation" => Cat::Conversation,
            "bug" => Cat::Daily,
            custom_tag => Cat::Custom(custom_tag.to_owned()),
        }
    }

    fn combine_ranked_entries(local_batch: EntryList, external_batch: EntryList, max_items: usize) -> EntryList {
        if max_items == 0 {
            return EntryList::new();
        }

        let mut combined = Vec::with_capacity(max_items.min(local_batch.len().saturating_add(external_batch.len())));
        let mut fingerprints = HashSet::new();

        for candidate in local_batch.into_iter().chain(external_batch) {
            if combined.len() >= max_items {
                return combined;
            }
            let dedup_key = format!("{}\0{}", candidate.key.to_lowercase(), candidate.content.to_lowercase());
            if fingerprints.insert(dedup_key) {
                combined.push(candidate);
            }
        }
        combined
    }

    fn decode_context_block(stdout_text: &str) -> Vec<MemoryEntry> {
        let mut inside_tag = false;
        let mut decoded = Vec::new();
        let stamp_rfc3339 = Local::now().to_rfc3339();

        for raw_line in stdout_text.lines() {
            let trimmed_line = raw_line.trim();
            if trimmed_line == "<lucid-context>" {
                inside_tag = true;
            } else if trimmed_line == "</lucid-context>" {
                break;
            } else if inside_tag
                && !trimmed_line.is_empty()
                && let Some(after_bullet) = trimmed_line.strip_prefix("- [")
                && let Some((kind_tag, tail_text)) = after_bullet.split_once(']')
            {
                let cleaned_body = tail_text.trim();
                if !cleaned_body.is_empty() {
                    let ordinal = decoded.len();
                    let decayed_score = (ordinal as f64).mul_add(-0.05, 1.0).max(0.1);
                    decoded.push(MemoryEntry {
                        origin: crate::memory::traits::MemoryEntryOrigin::RemoteUnscoped,
                        source_event_id: None,
                        id: format!("lucid:{ordinal}"),
                        key: format!("lucid_{ordinal}"),
                        content: cleaned_body.to_owned(),
                        category: Self::lucid_kind_to_category(kind_tag.trim()),
                        timestamp: stamp_rfc3339.clone(),
                        session_id: Option::None,
                        score: Some(decayed_score),
                        tags: None,
                        access_count: None,
                        useful_count: None,
                        source: None,
                        source_confidence: None,
                        verification_status: None,
                        lifecycle_state: None,
                        compressed_from: None,
                    });
                }
            }
        }
        decoded
    }

    fn format_store_cli_args(&self, record_key: &str, record_body: &str, cat: &MemoryCategory) -> Vec<String> {
        let kind_flag = Self::category_to_lucid_kind(cat);
        let root_display = self.project_root.display();
        [
            String::from("store"),
            format!("{record_key}: {record_body}"),
            format!("--type={kind_flag}"),
            format!("--project={root_display}"),
        ]
        .into()
    }

    fn format_context_cli_args(&self, search_text: &str) -> Vec<String> {
        let cap = self.context_token_cap;
        let root_display = self.project_root.display();
        [
            String::from("context"),
            search_text.to_owned(),
            format!("--budget={cap}"),
            format!("--project={root_display}"),
        ]
        .into()
    }

    async fn invoke_configured_cli(&self, cli_args: &[String], budget: Duration) -> AnyResult<String> {
        Self::run_lucid_command_raw(&self.cli_program, cli_args, budget).await
    }

    async fn push_store_mirror(&self, record_key: &str, record_body: &str, cat: &MemoryCategory) {
        let cli_args = self.format_store_cli_args(record_key, record_body, cat);
        if let Err(fault) = self.invoke_configured_cli(&cli_args, self.mirror_deadline_span).await {
            log_lucid_debug!(
                command = %crate::agent::diagnostics::text_class(&self.cli_program),
                error = %crate::agent::diagnostics::error_class(&fault),
                "External Lucid mirror store failed; local SQLite remains authoritative"
            );
        }
    }

    async fn fetch_external_context(&self, search_text: &str) -> anyhow::Result<Vec<MemoryEntry>> {
        let cli_args = self.format_context_cli_args(search_text);
        let raw_stdout = self.invoke_configured_cli(&cli_args, self.query_deadline_span).await?;
        Ok(Self::decode_context_block(&raw_stdout))
    }
}

#[async_trait::async_trait]
impl Memory for definitions::LucidBridgeStore {
    fn recovery_repository(&self) -> Option<&dyn crate::memory::recovery_authority::RecoveryRepository> {
        self.sqlite_store.recovery_repository()
    }

    async fn newest_owner_events_of_type(
        &self,
        principal: &MemoryPrincipal,
        event_type: &str,
        after_id: Option<i64>,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.sqlite_store
            .newest_owner_events_of_type(principal, event_type, after_id, limit)
            .await
    }

    async fn search_transcripts(
        &self,
        principal: &MemoryPrincipal,
        query: &str,
        session_key: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<TranscriptHit>> {
        self.sqlite_store
            .search_transcripts(principal, query, session_key, limit)
            .await
    }

    async fn excluded_transcript_rows(&self, row_ids: &[i64]) -> anyhow::Result<std::collections::HashSet<i64>> {
        self.sqlite_store.excluded_transcript_rows(row_ids).await
    }

    async fn message_event_ids_in_session(
        &self,
        principal: &crate::memory::MemoryPrincipal,
        event_ids: &[String],
    ) -> anyhow::Result<std::collections::HashSet<String>> {
        self.sqlite_store
            .message_event_ids_in_session(principal, event_ids)
            .await
    }

    async fn newest_core_entries(&self, principal: &MemoryPrincipal, limit: usize) -> anyhow::Result<Vec<MemoryEntry>> {
        self.sqlite_store.newest_core_entries(principal, limit).await
    }

    async fn warm_transcript_index(&self) -> anyhow::Result<()> {
        self.sqlite_store.warm_transcript_index().await
    }

    /// Never delegated: the mirror has no incarnation registry of its own.
    fn agent_registry(&self) -> Option<&dyn crate::memory::agent_registry::AgentRegistry> {
        None
    }

    fn supports_agent_scope(&self) -> bool {
        false
    }

    fn r#name(&self) -> &str {
        LUCID_BACKEND_ID
    }

    async fn mirror_operator_write(&self, key: &str, content: &str, category: &MemoryCategory) -> anyhow::Result<()> {
        self.sqlite_store.mirror_operator_write(key, content, category).await
    }

    async fn r#store(
        &'_ self,
        record_key: &str,
        record_body: &str,
        record_cat: MemoryCategory,
        session_scope: Option<&str>,
    ) -> AnyResult<()> {
        self.sqlite_store
            .store(record_key, record_body, record_cat.clone(), session_scope)
            .await?;
        self.push_store_mirror(record_key, record_body, &record_cat).await;
        Ok(())
    }

    /// Context-bearing writes go to the local SQLite store with their context,
    /// and skip Lucid mirroring when `require_owner_match` is set (D-026 N-1, R-INT2A F2).
    async fn store_with_context(
        &self,
        record_key: &str,
        record_body: &str,
        record_cat: MemoryCategory,
        session_scope: Option<&str>,
        context: Option<&crate::memory::principal::MemoryWriteContext>,
    ) -> anyhow::Result<()> {
        self.sqlite_store
            .store_with_context(record_key, record_body, record_cat.clone(), session_scope, context)
            .await?;
        if !context.is_some_and(|ctx| ctx.require_owner_match) {
            self.push_store_mirror(record_key, record_body, &record_cat).await;
        }
        Ok(())
    }

    async fn store_with_metadata(
        &self,
        record_key: &str,
        record_body: &str,
        record_cat: MemoryCategory,
        session_scope: Option<&str>,
        metadata: crate::memory::traits::MemoryStoreMetadata,
    ) -> anyhow::Result<()> {
        self.sqlite_store
            .store_with_metadata(record_key, record_body, record_cat.clone(), session_scope, metadata)
            .await?;
        self.push_store_mirror(record_key, record_body, &record_cat).await;
        Ok(())
    }

    async fn store_with_context_and_metadata(
        &self,
        record_key: &str,
        record_body: &str,
        record_cat: MemoryCategory,
        session_scope: Option<&str>,
        context: Option<&crate::memory::principal::MemoryWriteContext>,
        metadata: crate::memory::traits::MemoryStoreMetadata,
    ) -> anyhow::Result<()> {
        self.sqlite_store
            .store_with_context_and_metadata(
                record_key,
                record_body,
                record_cat.clone(),
                session_scope,
                context,
                metadata,
            )
            .await?;
        if !context.is_some_and(|ctx| ctx.require_owner_match) {
            self.push_store_mirror(record_key, record_body, &record_cat).await;
        }
        Ok(())
    }

    async fn r#recall(
        &'_ self,
        search_query: &str,
        max_results: usize,
        session_scope: Option<&str>,
    ) -> AnyResult<EntryList> {
        let sqlite_hits = self
            .sqlite_store
            .recall(search_query, max_results, session_scope)
            .await?;
        let enough_local =
            max_results == 0 || sqlite_hits.len() >= max_results || sqlite_hits.len() >= self.short_circuit_hits;
        if enough_local || self.cooldown_active() {
            return Ok(sqlite_hits);
        }

        match self.fetch_external_context(search_query).await {
            Ok(external_hits) => {
                self.reset_cooldown();
                if external_hits.is_empty() {
                    Ok(sqlite_hits)
                } else {
                    Ok(Self::combine_ranked_entries(sqlite_hits, external_hits, max_results))
                }
            }
            Err(fault) => {
                self.record_failure_timestamp();
                log_lucid_debug!(
                    command = %crate::agent::diagnostics::text_class(&self.cli_program),
                    error = %crate::agent::diagnostics::error_class(&fault),
                    "External Lucid context recall failed; returning local SQLite hits"
                );
                Ok(sqlite_hits)
            }
        }
    }

    async fn count_rehearsal_hits(
        &self,
        query: &str,
        limit: u8,
        context: &crate::memory::principal::MemoryWriteContext,
        deadline: std::time::Instant,
    ) -> anyhow::Result<u32> {
        self.sqlite_store
            .count_rehearsal_hits(query, limit, context, deadline)
            .await
    }

    async fn retrieve_decision_memory(
        &self,
        query: &str,
        limit: u8,
        context: &super::principal::MemoryWriteContext,
        session_id: Option<&str>,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Vec<DecisionMemoryHit>> {
        self.sqlite_store
            .retrieve_decision_memory(query, limit, context, session_id, deadline)
            .await
    }

    async fn retrieve_decision_documents(
        &self,
        query: &str,
        limit: u8,
        principal: &super::traits::MemoryPrincipal,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Vec<super::traits::DecisionDocumentHit>> {
        self.sqlite_store
            .retrieve_decision_documents(query, limit, principal, deadline)
            .await
    }

    async fn retrieve_decision_session(
        &self,
        principal: &super::traits::MemoryPrincipal,
        before_event_id: &str,
        limit: u8,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Vec<super::traits::DecisionSessionHit>> {
        self.sqlite_store
            .retrieve_decision_session(principal, before_event_id, limit, deadline)
            .await
    }

    async fn recall_with_context(
        &self,
        query: &str,
        limit: usize,
        session_id: Option<&str>,
        context: Option<&crate::memory::principal::MemoryWriteContext>,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        if context.is_some_and(|ctx| ctx.require_owner_match) {
            return self
                .sqlite_store
                .recall_with_context(query, limit, session_id, context)
                .await;
        }
        self.recall(query, limit, session_id).await
    }

    async fn r#get(&self, lookup_key: &str) -> anyhow::Result<Option<MemoryEntry>> {
        self.sqlite_store.get(lookup_key).await
    }

    async fn get_with_context(
        &self,
        key: &str,
        context: Option<&crate::memory::principal::MemoryWriteContext>,
    ) -> anyhow::Result<Option<MemoryEntry>> {
        if context.is_some_and(|ctx| ctx.require_owner_match) {
            return self.sqlite_store.get_with_context(key, context).await;
        }
        self.get(key).await
    }

    async fn r#list(
        &'_ self,
        filter_cat: Option<&MemoryCategory>,
        session_scope: Option<&str>,
    ) -> AnyResult<EntryList> {
        self.sqlite_store.list(filter_cat, session_scope).await
    }

    async fn list_owner_ids(
        &self,
        category: &MemoryCategory,
    ) -> anyhow::Result<Option<std::collections::HashMap<String, Option<String>>>> {
        self.sqlite_store.list_owner_ids(category).await
    }

    async fn r#forget(&self, target_key: &str) -> anyhow::Result<bool> {
        self.sqlite_store.forget(target_key).await
    }

    async fn forgotten_token_digests(
        &self,
        workspace_id: &str,
        owner_id: Option<&str>,
    ) -> anyhow::Result<std::collections::HashSet<String>> {
        self.sqlite_store.forgotten_token_digests(workspace_id, owner_id).await
    }

    async fn delete_session_prefix_row(&self, row_id: i64) -> anyhow::Result<usize> {
        self.sqlite_store.delete_session_prefix_row(row_id).await
    }

    async fn forget_with_context(
        &self,
        key: &str,
        context: Option<&crate::memory::principal::MemoryWriteContext>,
    ) -> anyhow::Result<bool> {
        if context.is_some_and(|ctx| ctx.require_owner_match) {
            return self.sqlite_store.forget_with_context(key, context).await;
        }
        self.forget(key).await
    }

    async fn increment_useful_count(&self, id: &str) -> anyhow::Result<()> {
        self.sqlite_store.increment_useful_count(id).await
    }

    async fn r#count(&self) -> anyhow::Result<usize> {
        self.sqlite_store.count().await
    }

    async fn r#health_check(&self) -> bool {
        self.sqlite_store.health_check().await
    }

    async fn reindex(&self) -> anyhow::Result<usize> {
        self.sqlite_store.reindex().await
    }

    async fn read_router_history(
        &self,
        evidence: super::RouterHistoryReadEvidence,
        deadline: Instant,
    ) -> anyhow::Result<super::RouterHistoryRead> {
        self.sqlite_store.read_router_history(evidence, deadline).await
    }

    async fn commit_router_history(
        &self,
        evidence: &super::RouterHistoryWriteEvidence,
        deadline: Instant,
    ) -> anyhow::Result<super::RouterHistoryCommitReceipt> {
        self.sqlite_store.commit_router_history(evidence, deadline).await
    }

    async fn read_router_learning(
        &self,
        evidence: &super::traits::RouterLearningEvidence,
        deadline: Instant,
    ) -> anyhow::Result<super::traits::RouterLearningRead> {
        self.sqlite_store.read_router_learning(evidence, deadline).await
    }

    async fn commit_router_learning(
        &self,
        evidence: &super::traits::RouterLearningEvidence,
        expected_version: i64,
        next: &super::traits::RouterLearningSnapshot,
        deadline: Instant,
    ) -> anyhow::Result<super::traits::RouterLearningCommit> {
        self.sqlite_store
            .commit_router_learning(evidence, expected_version, next, deadline)
            .await
    }

    fn workspace_dir(&self) -> Option<std::path::PathBuf> {
        self.sqlite_store.workspace_dir()
    }

    async fn acquire_ingress_lifetime(
        &self,
        workspace_id: &str,
        token: &str,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Arc<dyn crate::memory::ingress_recovery::IngressLifetime>> {
        self.sqlite_store
            .acquire_ingress_lifetime(workspace_id, token, deadline)
            .await
    }
    async fn append_ingress_input(
        &self,
        input: MessageEventInput,
        capsule: crate::memory::ingress_recovery::IngressCapsule,
        lifetime: Arc<dyn crate::memory::ingress_recovery::IngressLifetime>,
        deadline: std::time::Instant,
        attestation: Option<crate::memory::ingress_recovery::IngressAttestation>,
    ) -> anyhow::Result<crate::memory::ingress_recovery::IngressAppendOutcome> {
        self.sqlite_store
            .append_ingress_input(input, capsule, lifetime, deadline, attestation)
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
        self.sqlite_store
            .list_ingress_recovery_candidates(scope, current, phase, after_id, limit, deadline)
            .await
    }
    async fn read_ingress_event(
        &self,
        scope: &crate::memory::ingress_recovery::IngressRecoveryScope,
        lookup: &crate::memory::ingress_recovery::IngressEventLookup,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Option<MessageEvent>> {
        self.sqlite_store.read_ingress_event(scope, lookup, deadline).await
    }
    async fn claim_ingress_recovery(
        &self,
        workspace_id: &str,
        token: &str,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Option<crate::memory::ingress_recovery::IngressRecoveryClaim>> {
        self.sqlite_store
            .claim_ingress_recovery(workspace_id, token, deadline)
            .await
    }
    async fn commit_ingress_recovery(
        &self,
        commit: crate::memory::ingress_recovery::IngressRecoveryCommit,
    ) -> anyhow::Result<MessageEvent> {
        self.sqlite_store.commit_ingress_recovery(commit).await
    }
    async fn commit_orphaned_ingress_recovery(
        &self,
        commit: crate::memory::ingress_recovery::IngressRecoveryCommit,
    ) -> anyhow::Result<MessageEvent> {
        self.sqlite_store.commit_orphaned_ingress_recovery(commit).await
    }
    async fn commit_recovery_terminal(
        &self,
        commit: crate::memory::recovery_authority::RecoveryTerminalCommit,
        deadline: std::time::Instant,
    ) -> anyhow::Result<crate::memory::recovery_authority::RecoveryTerminalOutcome> {
        self.sqlite_store.commit_recovery_terminal(commit, deadline).await
    }
    async fn commit_owned_admission_failure(
        &self,
        event: MessageEventInput,
        ingress: crate::memory::ingress_recovery::IngressRecoveryCommit,
    ) -> anyhow::Result<MessageEvent> {
        self.sqlite_store.commit_owned_admission_failure(event, ingress).await
    }
    async fn append_message_event_until(
        &self,
        input: MessageEventInput,
        deadline: std::time::Instant,
    ) -> anyhow::Result<MessageEvent> {
        self.sqlite_store.append_message_event_until(input, deadline).await
    }
    async fn project_console_message_until(
        &self,
        event: &MessageEvent,
        deadline: std::time::Instant,
    ) -> anyhow::Result<()> {
        self.sqlite_store.project_console_message_until(event, deadline).await
    }

    async fn append_message_event(&self, input: MessageEventInput) -> anyhow::Result<MessageEvent> {
        self.sqlite_store.append_message_event(input).await
    }

    async fn append_message_events(&self, inputs: Vec<MessageEventInput>) -> Vec<anyhow::Result<MessageEvent>> {
        self.sqlite_store.append_message_events(inputs).await
    }

    async fn copy_events_for_branch(
        &self,
        plan: crate::memory::branch_copy::BranchCopyPlan,
    ) -> anyhow::Result<crate::memory::branch_copy::BranchCopyResult> {
        self.sqlite_store.copy_events_for_branch(plan).await
    }

    async fn store_session_snapshot(
        &self,
        record_key: &str,
        record_body: &str,
        session_scope: Option<&str>,
    ) -> anyhow::Result<()> {
        self.sqlite_store
            .store_session_snapshot(record_key, record_body, session_scope)
            .await?;
        self.push_store_mirror(record_key, record_body, &MemoryCategory::Conversation)
            .await;
        Ok(())
    }

    async fn store_session_snapshot_with_metadata(
        &self,
        record_key: &str,
        record_body: &str,
        session_scope: Option<&str>,
        metadata: crate::memory::traits::MemoryStoreMetadata,
    ) -> anyhow::Result<()> {
        self.sqlite_store
            .store_session_snapshot_with_metadata(record_key, record_body, session_scope, metadata)
            .await?;
        self.push_store_mirror(record_key, record_body, &MemoryCategory::Conversation)
            .await;
        Ok(())
    }

    async fn find_message_event_by_idempotency_key(
        &self,
        workspace_id: &str,
        idempotency_key: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        self.sqlite_store
            .find_message_event_by_idempotency_key(workspace_id, idempotency_key)
            .await
    }

    async fn rewrite_tool_ledger_output(
        &self,
        workspace_id: &str,
        terminal_key: &str,
        effective_text: &str,
    ) -> anyhow::Result<bool> {
        self.sqlite_store
            .rewrite_tool_ledger_output(workspace_id, terminal_key, effective_text)
            .await
    }

    async fn delete_tool_output_document(&self, document_id: &str) -> anyhow::Result<bool> {
        self.sqlite_store.delete_tool_output_document(document_id).await
    }

    async fn replace_tool_ledger_payload(
        &self,
        workspace_id: &str,
        terminal_key: &str,
        payload: crate::memory::SealedLedgerPayload,
    ) -> anyhow::Result<bool> {
        self.sqlite_store
            .replace_tool_ledger_payload(workspace_id, terminal_key, payload)
            .await
    }

    async fn list_console_conversation_turns(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        limit: usize,
        offset: usize,
    ) -> anyhow::Result<Vec<crate::memory::ConversationTurn>> {
        principal.reject_named_scope()?;
        self.sqlite_store
            .list_console_conversation_turns(principal, session_key, limit, offset)
            .await
    }

    async fn list_console_terminal_events(
        &self,
        workspace_id: &str,
        session_key: &str,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.sqlite_store
            .list_console_terminal_events(workspace_id, session_key, after_id, limit)
            .await
    }

    async fn project_console_message(&self, event: &MessageEvent) -> anyhow::Result<()> {
        self.sqlite_store.project_console_message(event).await
    }

    async fn list_worker_launch_events(
        &self,
        workspace_id: &str,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.sqlite_store
            .list_worker_launch_events(workspace_id, after_id, limit)
            .await
    }

    async fn list_owned_message_events_by_type(
        &self,
        workspace_id: &str,
        owner_id: &str,
        event_type: &str,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.sqlite_store
            .list_owned_message_events_by_type(workspace_id, owner_id, event_type, after_id, limit)
            .await
    }

    async fn find_owned_message_event_by_idempotency_key(
        &self,
        workspace_id: &str,
        owner_id: &str,
        idempotency_key: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        self.sqlite_store
            .find_owned_message_event_by_idempotency_key(workspace_id, owner_id, idempotency_key)
            .await
    }

    async fn find_owned_message_event(
        &self,
        workspace_id: &str,
        owner_id: &str,
        event_id: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        self.sqlite_store
            .find_owned_message_event(workspace_id, owner_id, event_id)
            .await
    }

    async fn list_message_events_since(
        &self,
        principal: &MemoryPrincipal,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        principal.reject_named_scope()?;
        self.sqlite_store
            .list_message_events_since(principal, after_id, limit)
            .await
    }

    async fn list_message_events_recent(
        &self,
        principal: &MemoryPrincipal,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.sqlite_store.list_message_events_recent(principal, limit).await
    }

    async fn load_recent_shared_context(&self, query: SharedContextQuery) -> anyhow::Result<Vec<MessageEvent>> {
        self.sqlite_store.load_recent_shared_context(query).await
    }

    async fn load_recent_session_context(&self, query: SessionContextQuery) -> anyhow::Result<Vec<MessageEvent>> {
        self.sqlite_store.load_recent_session_context(query).await
    }

    async fn load_session_context_before(
        &self,
        query: SessionContextQuery,
        before_id: i64,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.sqlite_store.load_session_context_before(query, before_id).await
    }

    async fn session_events_of_type_before(
        &self,
        principal: &crate::memory::MemoryPrincipal,
        session_key: &str,
        event_type: &str,
        before_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.sqlite_store
            .session_events_of_type_before(principal, session_key, event_type, before_id, limit)
            .await
    }

    async fn append_memory_event(&self, input: MemoryEventInput) -> anyhow::Result<MemoryEvent> {
        self.sqlite_store.append_memory_event(input).await
    }

    async fn move_to_trash(&self, key: &str, reason: &str, grace_days: u32) -> anyhow::Result<Option<String>> {
        self.sqlite_store.move_to_trash(key, reason, grace_days).await
    }

    async fn create_evolution_proposal(
        &self,
        draft: crate::self_system::evolution::EvolutionProposalDraft,
    ) -> anyhow::Result<String> {
        self.sqlite_store.create_evolution_proposal(draft).await
    }

    async fn list_evolution_proposals(
        &self,
        principal: &MemoryPrincipal,
        filter: crate::self_system::evolution::ProposalFilter,
    ) -> anyhow::Result<Vec<crate::self_system::evolution::EvolutionProposalDraft>> {
        self.sqlite_store.list_evolution_proposals(principal, filter).await
    }

    async fn get_evolution_proposal(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
    ) -> anyhow::Result<Option<crate::self_system::evolution::EvolutionProposalDraft>> {
        self.sqlite_store.get_evolution_proposal(principal, draft_id).await
    }

    async fn update_evolution_proposal_status(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
        update: crate::self_system::evolution::ProposalStatusUpdate,
    ) -> anyhow::Result<()> {
        self.sqlite_store
            .update_evolution_proposal_status(principal, draft_id, update)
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
        self.sqlite_store
            .append_evolution_proposal_event(principal, draft_id, event_type, actor, payload_json)
            .await
    }

    async fn list_memory_events_since(
        &self,
        principal: &MemoryPrincipal,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MemoryEvent>> {
        self.sqlite_store
            .list_memory_events_since(principal, after_id, limit)
            .await
    }

    async fn list_memory_events_recent(
        &self,
        principal: &MemoryPrincipal,
        limit: usize,
    ) -> anyhow::Result<Vec<MemoryEvent>> {
        self.sqlite_store.list_memory_events_recent(principal, limit).await
    }

    async fn ingest_document(&self, input: DocumentIngestInput) -> anyhow::Result<DocumentRecord> {
        self.sqlite_store.ingest_document(input).await
    }

    async fn search_document_chunks(
        &self,
        principal: &MemoryPrincipal,
        query: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<DocumentSearchResult>> {
        self.sqlite_store.search_document_chunks(principal, query, limit).await
    }

    async fn get_document_chunk(&self, chunk_id: &str) -> anyhow::Result<Option<DocumentChunkRecord>> {
        self.sqlite_store.get_document_chunk(chunk_id).await
    }

    async fn get_document_chunk_scoped(
        &self,
        chunk_id: &str,
        principal: &MemoryPrincipal,
    ) -> anyhow::Result<Option<DocumentChunkRecord>> {
        self.sqlite_store.get_document_chunk_scoped(chunk_id, principal).await
    }

    async fn link_memory_source(&self, input: MemoryLinkInput) -> anyhow::Result<MemoryLink> {
        self.sqlite_store.link_memory_source(input).await
    }

    async fn append_retrieval_trace(&self, input: RetrievalTraceInput) -> anyhow::Result<RetrievalTrace> {
        self.sqlite_store.append_retrieval_trace(input).await
    }

    async fn append_compaction_run(&self, input: CompactionRunInput) -> anyhow::Result<CompactionRun> {
        self.sqlite_store.append_compaction_run(input).await
    }
}

impl definitions::LucidBridgeStore {
    async fn run_lucid_command_raw(lucid_cmd: &str, cli_argv: &[String], budget: Duration) -> anyhow::Result<String> {
        let mut subproc = Command::new(lucid_cmd);
        subproc.args(cli_argv).kill_on_drop(true);

        let completed = match timeout(budget, subproc.output()).await {
            Ok(io_res) => io_res?,
            Err(_elapsed) => anyhow::bail!("lucid subprocess exceeded {}ms deadline", budget.as_millis()),
        };

        if completed.status.success() {
            Ok(String::from_utf8_lossy(&completed.stdout).into_owned())
        } else {
            let err_text = String::from_utf8_lossy(&completed.stderr);
            anyhow::bail!("lucid subprocess exited with failure: {err_text}")
        }
    }
}

#[cfg(all(test, unix, not(doc)))]
mod tests {
    #![allow(
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr,
        clippy::disallowed_types,
        clippy::disallowed_methods,
        clippy::needless_collect,
        clippy::unreadable_literal,
        clippy::literal_string_with_formatting_args
    )]
    use super::*;
    use crate::memory::traits::MemoryReadMode;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    const HANG_GUARD: Duration = Duration::from_mins(1);

    fn make_temp_workspace() -> TempDir {
        TempDir::new().expect("test: create lucid workspace")
    }

    fn write_executable_shell_stub(folder: &Path, filename: &str, body: &str) -> String {
        let file_path = folder.join(filename);
        fs::write(&file_path, body).expect("write stub script");
        let mut permissions = fs::metadata(&file_path).expect("stat stub").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&file_path, permissions).expect("chmod stub");
        file_path.to_string_lossy().into_owned()
    }

    fn create_canned_lucid_stub(folder: &Path) -> String {
        let body = concat!(
            "#!/usr/bin/env bash\n",
            "set -eu\n",
            "case \"${1:-}\" in\n",
            "  store) printf '%s\\n' '{\"ok\":true}'; exit 0 ;;\n",
            "  context)\n",
            "    printf '%s\\n' '<lucid-context>' 'Snapshot preamble' ",
            "'- [decision] Use token refresh middleware' ",
            "'- [context] Working in src/auth.rs' ",
            "'</lucid-context>'\n",
            "    exit 0 ;;\n",
            "  *) printf 'unknown subcommand\\n' >&2; exit 2 ;;\n",
            "esac\n",
        );
        write_executable_shell_stub(folder, "mock-lucid-ok.sh", body)
    }

    fn create_slow_lucid_stub(folder: &Path) -> String {
        let body = concat!(
            "#!/usr/bin/env bash\n",
            "set -eu\n",
            "case \"${1:-}\" in\n",
            "  store) printf '%s\\n' '{\"ok\":true}'; exit 0 ;;\n",
            "  context)\n",
            "    sleep 0.2\n",
            "    printf '%s\\n' '<lucid-context>' '- [decision] Delayed token refresh guidance' '</lucid-context>'\n",
            "    exit 0 ;;\n",
            "  *) exit 2 ;;\n",
            "esac\n",
        );
        write_executable_shell_stub(folder, "mock-lucid-slow.sh", body)
    }

    fn create_recording_lucid_stub(folder: &Path, log_file: &Path) -> String {
        let log_target = log_file.display();
        let body = format!(
            "#!/usr/bin/env bash\nset -eu\ncase \"${{1:-}}\" in\n  store) printf '%s\\n' '{{\"ok\":true}}'; exit 0 ;;\n  context)\n    printf 'invoked\\n' >> \"{log_target}\"\n    printf '%s\\n' '<lucid-context>' '- [decision] fallback external item' '</lucid-context>'\n    exit 0 ;;\n  *) exit 2 ;;\nesac\n"
        );
        write_executable_shell_stub(folder, "mock-lucid-record.sh", &body)
    }

    fn create_error_lucid_stub(folder: &Path, log_file: &Path) -> String {
        let log_target = log_file.display();
        let body = format!(
            "#!/usr/bin/env bash\nset -eu\ncase \"${{1:-}}\" in\n  store) printf '%s\\n' '{{\"ok\":true}}'; exit 0 ;;\n  context)\n    printf 'invoked\\n' >> \"{log_target}\"\n    printf 'external backend fault\\n' >&2\n    exit 1 ;;\n  *) exit 2 ;;\nesac\n"
        );
        write_executable_shell_stub(folder, "mock-lucid-err.sh", &body)
    }

    fn build_lucid_fixture(workspace_root: &Path, program: String) -> LucidMemory {
        let sqlite_backend = SqliteMemory::new(workspace_root).expect("open sqlite");
        let default_tuning = (
            FALLBACK_CONTEXT_BUDGET,
            3_usize,
            HANG_GUARD,
            Duration::from_millis(450),
            Duration::from_millis(2000),
        );
        LucidMemory::configured_for_test(workspace_root, sqlite_backend, program, default_tuning)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn decision_memory_reads_use_local_sqlite_without_lucid_process() {
        let workspace = make_temp_workspace();
        let call_log = workspace.path().join("invocations.txt");
        let cmd = create_recording_lucid_stub(workspace.path(), &call_log);
        let memory = build_lucid_fixture(workspace.path(), cmd);
        let context = crate::memory::principal::MemoryWriteContext {
            agent_partition: None,
            session_key: None,
            workspace_id: Some(workspace.path().to_string_lossy().into_owned()),
            channel: Some("cli".into()),
            chat_type: Some("private".into()),
            chat_id: Some("agent:prx_run".into()),
            raw_sender: Some("prx_user".into()),
            ..Default::default()
        };
        memory
            .sqlite_store
            .store_with_context(
                "prx_rehearsal_note",
                "prx_rehearsal_keyword scoped note",
                MemoryCategory::Conversation,
                None,
                Some(&context),
            )
            .await
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        assert_eq!(
            memory
                .count_rehearsal_hits("prx_rehearsal_keyword", 5, &context, deadline)
                .await
                .unwrap(),
            1
        );
        let hits = memory
            .retrieve_decision_memory("prx_rehearsal_keyword", 5, &context, None, deadline)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].content, "prx_rehearsal_keyword scoped note");
        assert!(
            !call_log.exists(),
            "decision Memory reads must not call the Lucid service"
        );
    }

    fn snapshot_text(workspace: &Path) -> String {
        crate::memory::snapshot::export_snapshot(workspace).unwrap();
        fs::read_to_string(workspace.join(crate::memory::snapshot::SNAPSHOT_FILENAME)).unwrap_or_default()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_network_callers_write_on_lucid_keeps_its_owner_and_stays_out_of_the_snapshot() {
        let workspace = make_temp_workspace();
        let memory = build_lucid_fixture(workspace.path(), String::from("missing-lucid-cli-bin"));
        let context = crate::memory::MemoryWriteContext {
            agent_partition: None,
            session_key: None,
            channel: Some("webhook".to_string()),
            sender_id: Some("webhook-owner".to_string()),
            ..crate::memory::MemoryWriteContext::default()
        };
        let core_cat = MemoryCategory::Core;
        memory
            .store_with_context(
                "net-note",
                "webhook caller text",
                core_cat,
                Option::None,
                Some(&context),
            )
            .await
            .unwrap();
        let owners = memory
            .list_owner_ids(&MemoryCategory::Core)
            .await
            .unwrap()
            .unwrap_or_default();
        assert_eq!(
            owners.values().cloned().collect::<Vec<_>>(),
            vec![Some("webhook-owner".to_string())],
            "the row keeps its owner"
        );
        drop(memory);
        let snapshot = snapshot_text(workspace.path());
        assert!(!snapshot.contains("webhook caller text"), "{snapshot}");
    }

    #[cfg(feature = "wasm-plugins")]
    #[tokio::test(flavor = "current_thread")]
    async fn a_plugin_write_on_lucid_stays_out_of_the_snapshot() {
        let workspace = make_temp_workspace();
        let memory = build_lucid_fixture(workspace.path(), String::from("missing-lucid-cli-bin"));
        crate::plugins::capabilities::common::store_plugin_memory(&memory, "sample-plugin", "plugin text", "core")
            .await
            .unwrap();
        drop(memory);
        let snapshot = snapshot_text(workspace.path());
        assert!(!snapshot.contains("plugin text"), "{snapshot}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reports_lucid_backend_identifier() {
        let workspace = make_temp_workspace();
        let store = build_lucid_fixture(workspace.path(), String::from("missing-lucid-cli-bin"));
        assert_eq!(store.name(), "lucid");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn persists_locally_when_external_binary_is_unavailable() {
        let workspace = make_temp_workspace();
        let store = build_lucid_fixture(workspace.path(), String::from("missing-lucid-cli-bin"));
        let write_fut = store.store("runtime_lang", "Rust systems stack", MemoryCategory::Core, Option::None);
        write_fut.await.expect("store succeeds locally");

        let fetched = store.get("runtime_lang").await.expect("get").expect("present");
        assert_eq!(fetched.content, "Rust systems stack");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn merges_external_context_with_sqlite_entries() {
        let workspace = make_temp_workspace();
        let stub = create_canned_lucid_stub(workspace.path());
        let store = build_lucid_fixture(workspace.path(), stub);
        let core_cat = MemoryCategory::Core;
        let seed_fut = store.store("sqlite_auth_item", "Authoritative sqlite auth", core_cat, Option::None);
        seed_fut.await.expect("seed local");

        let recalled = store.recall("auth", 5, Option::None).await.expect("recall");
        assert!(
            recalled
                .into_iter()
                .filter(|item| {
                    item.content.contains("Authoritative sqlite auth")
                        || item.content.contains("Use token refresh middleware")
                })
                .count()
                >= 2
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn waits_for_delayed_external_context_within_budget() {
        let workspace = make_temp_workspace();
        let stub = create_slow_lucid_stub(workspace.path());
        let store = build_lucid_fixture(workspace.path(), stub);
        let core_cat = MemoryCategory::Core;
        let seed_fut = store.store("sqlite_auth_item", "Authoritative sqlite auth", core_cat, Option::None);
        seed_fut.await.expect("seed local");

        let recalled = store.recall("auth", 5, Option::None).await.expect("recall");
        assert!(
            recalled
                .into_iter()
                .filter(|item| {
                    item.content.contains("Authoritative sqlite auth")
                        || item.content.contains("Delayed token refresh guidance")
                })
                .count()
                >= 2
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn short_circuits_external_invocation_once_local_threshold_is_met() {
        let workspace = make_temp_workspace();
        let call_log = workspace.path().join("short_circuit.log");
        let stub = create_recording_lucid_stub(workspace.path(), &call_log);
        let sqlite_backend = SqliteMemory::new(workspace.path()).expect("open sqlite");
        let tuning = (
            256_usize,
            1_usize,
            Duration::from_millis(600),
            Duration::from_millis(350),
            Duration::from_secs(3),
        );
        let store = LucidMemory::configured_for_test(workspace.path(), sqlite_backend, stub, tuning);
        let core_cat = MemoryCategory::Core;
        let seed_fut = store.store("local_policy", "SQLite satisfies rust query", core_cat, Option::None);
        seed_fut.await.expect("seed local");

        let recalled = store.recall("rust", 5, Option::None).await.expect("recall");
        assert!(
            recalled
                .into_iter()
                .any(|item| item.content.contains("SQLite satisfies rust query"))
        );
        let logged = tokio::fs::read_to_string(&call_log).await.unwrap_or_default();
        assert!(logged.trim().is_empty(), "unexpected external calls: {logged}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn suppresses_repeated_external_invocations_during_failure_cooldown() {
        let workspace = make_temp_workspace();
        let call_log = workspace.path().join("cooldown_invocations.log");
        let stub = create_error_lucid_stub(workspace.path(), &call_log);
        let sqlite_backend = SqliteMemory::new(workspace.path()).expect("open sqlite");
        let tuning = (
            256_usize,
            50_usize,
            HANG_GUARD,
            Duration::from_millis(350),
            Duration::from_hours(1),
        );
        let store = LucidMemory::configured_for_test(workspace.path(), sqlite_backend, stub, tuning);

        let attempt_one = store.recall("auth", 5, Option::None).await.expect("first recall");
        let attempt_two = store.recall("auth", 5, Option::None).await.expect("second recall");
        assert!(attempt_one.is_empty());
        assert!(attempt_two.is_empty());

        let logged = tokio::fs::read_to_string(&call_log).await.unwrap_or_default();
        assert_eq!(logged.lines().count(), 1);
    }

    const LUCID_WORKSPACE: &str = "ws-lucid";
    const LUCID_OWNER: &str = "owner:ws-lucid:agent:issuer-a.example:shared-subject";
    const LUCID_OTHER_OWNER: &str = "owner:ws-lucid:agent:issuer-b.example:shared-subject";
    const LUCID_KEY: &str = "first-owner-note";
    const LUCID_CONTENT: &str = "alpha rollout note authored by the first owner";
    const LUCID_QUERY: &str = "rollout";

    fn lucid_owner_context(owner_id: &str, isolated: bool) -> crate::memory::principal::MemoryWriteContext {
        crate::memory::principal::MemoryWriteContext {
            agent_partition: None,
            session_key: None,
            workspace_id: Some(LUCID_WORKSPACE.to_string()),
            channel: Some("mcp".to_string()),
            chat_type: Some("gateway".to_string()),
            chat_id: Some("mcp:shared-subject".to_string()),
            sender_id: Some(owner_id.to_string()),
            raw_sender: Some("shared-subject".to_string()),
            owner_id: Some(owner_id.to_string()),
            require_owner_match: isolated,
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn owner_isolated_reads_reach_the_callers_own_rows_in_the_local_store() {
        let workspace = make_temp_workspace();
        let writer = lucid_owner_context(LUCID_OWNER, false);
        let core_cat = MemoryCategory::Core;
        {
            let seeder = SqliteMemory::new(workspace.path()).unwrap();
            seeder
                .store_with_context_and_metadata(
                    LUCID_KEY,
                    LUCID_CONTENT,
                    core_cat,
                    Option::None,
                    Some(&writer),
                    crate::memory::traits::MemoryStoreMetadata {
                        workspace_id: Some(LUCID_WORKSPACE.to_string()),
                        owner_id: Some(LUCID_OWNER.to_string()),
                        channel: Some("mcp".to_string()),
                        ..crate::memory::traits::MemoryStoreMetadata::default()
                    },
                )
                .await
                .unwrap();
        }

        let tuning = (
            256_usize,
            1_usize,
            Duration::from_millis(600),
            Duration::from_millis(350),
            Duration::from_secs(3),
        );
        let memory = LucidMemory::configured_for_test(
            workspace.path(),
            SqliteMemory::new(workspace.path()).unwrap(),
            create_canned_lucid_stub(workspace.path()),
            tuning,
        );

        let owner = lucid_owner_context(LUCID_OWNER, true);
        let recalled = memory
            .recall_with_context(LUCID_QUERY, 10, None, Some(&owner))
            .await
            .unwrap();
        assert!(
            recalled.iter().any(|entry| entry.key == LUCID_KEY),
            "an owner-isolated caller must still read its own rows on the lucid backend: {:?}",
            recalled.iter().map(|entry| entry.key.as_str()).collect::<Vec<_>>()
        );
        assert!(
            memory
                .get_with_context(LUCID_KEY, Some(&owner))
                .await
                .unwrap()
                .is_some(),
            "and by exact key too"
        );

        let other = lucid_owner_context(LUCID_OTHER_OWNER, true);
        assert!(
            memory
                .recall_with_context(LUCID_QUERY, 10, None, Some(&other))
                .await
                .unwrap()
                .is_empty(),
            "forwarding must not reopen the boundary for a different owner"
        );
        assert!(
            memory
                .get_with_context(LUCID_KEY, Some(&other))
                .await
                .unwrap()
                .is_none(),
            "nor for its exact-key read"
        );

        assert!(
            memory
                .recall_with_context_mode(LUCID_QUERY, 10, None, Some(&other), MemoryReadMode::Observe)
                .await
                .unwrap()
                .is_empty(),
            "Observe must not reopen the owner boundary on the lucid backend"
        );
        assert!(
            memory
                .get_with_context_mode(LUCID_KEY, Some(&other), MemoryReadMode::Observe)
                .await
                .unwrap()
                .is_none(),
            "nor for the keyed read"
        );
        assert!(
            memory
                .recall_with_context_mode(LUCID_QUERY, 10, None, Some(&owner), MemoryReadMode::Observe)
                .await
                .unwrap()
                .iter()
                .any(|entry| entry.key == LUCID_KEY),
            "and the owner still reads its own row through the mode variant"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_non_isolated_context_read_keeps_the_historical_lucid_path() {
        let workspace = make_temp_workspace();
        let tuning = (
            256_usize,
            99_usize,
            HANG_GUARD,
            Duration::from_secs(2),
            Duration::from_hours(1),
        );
        let memory = LucidMemory::configured_for_test(
            workspace.path(),
            SqliteMemory::new(workspace.path()).unwrap(),
            create_canned_lucid_stub(workspace.path()),
            tuning,
        );
        memory
            .store(LUCID_KEY, LUCID_CONTENT, MemoryCategory::Core, Option::None)
            .await
            .unwrap();

        let reader = lucid_owner_context(LUCID_OWNER, false);
        let with_context = memory
            .recall_with_context(LUCID_QUERY, 5, None, Some(&reader))
            .await
            .unwrap()
            .into_iter()
            .map(|entry| entry.content)
            .collect::<Vec<_>>();
        let historical = memory
            .recall(LUCID_QUERY, 5, None)
            .await
            .unwrap()
            .into_iter()
            .map(|entry| entry.content)
            .collect::<Vec<_>>();
        assert!(
            historical.iter().any(|content| content.contains(LUCID_CONTENT)),
            "sanity: the historical answer is not empty, or the equality below is vacuous: {historical:?}"
        );
        assert_eq!(
            with_context, historical,
            "a non-isolated context read must answer exactly what the context-free recall answers"
        );

        assert_eq!(
            memory
                .get_with_context(LUCID_KEY, Some(&reader))
                .await
                .unwrap()
                .map(|entry| entry.content),
            memory.get(LUCID_KEY).await.unwrap().map(|entry| entry.content),
            "and the keyed read likewise"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_owner_isolated_caller_forgets_its_own_row_and_only_that() {
        let workspace = make_temp_workspace();
        let memory = build_lucid_fixture(workspace.path(), create_canned_lucid_stub(workspace.path()));
        let owner = lucid_owner_context(LUCID_OWNER, true);
        let other = lucid_owner_context(LUCID_OTHER_OWNER, true);
        let core_cat = MemoryCategory::Core;
        memory
            .store_with_context(LUCID_KEY, LUCID_CONTENT, core_cat.clone(), Option::None, Some(&owner))
            .await
            .unwrap();
        memory
            .store_with_context("second-owner-note", "beta note", core_cat, Option::None, Some(&other))
            .await
            .unwrap();

        assert!(
            !memory
                .forget_with_context("second-owner-note", Some(&owner))
                .await
                .unwrap(),
            "an isolated caller must not delete another owner's row"
        );
        assert!(
            memory
                .get_with_context("second-owner-note", Some(&other))
                .await
                .unwrap()
                .is_some(),
            "the other owner's row survives"
        );

        assert!(
            memory.forget_with_context(LUCID_KEY, Some(&owner)).await.unwrap(),
            "an isolated caller forgets its own row on lucid"
        );
        assert!(
            memory
                .get_with_context(LUCID_KEY, Some(&owner))
                .await
                .unwrap()
                .is_none(),
            "and the row is gone"
        );
    }
}
