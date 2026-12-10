//! Bounded read-only selected-memory retrieval view and default prompt-context formatting.

use crate::memory::principal::MemoryWriteContext;
use crate::memory::traits::{
    ChatProfile, ConversationSessionSummary, ConversationTurn, MemoryCategory, MemoryEntry, MemoryPrincipal,
    MemoryReadMode, MessageEvent,
};
use crate::memory::{self, Memory};
use async_trait::async_trait as prx_async_trait;
use std::collections::HashMap;
use std::fmt::Write;

/// Asynchronous callback that formats bounded [`Memory`] recall hits into prompt context.
#[prx_async_trait]
pub trait MemoryLoader: Sync + Send {
    /// Query `store` for entries relevant to `query_text` and render prompt context text.
    async fn load_context(&'_ self, store: &'_ dyn Memory, query_text: &'_ str) -> anyhow::Result<String>;
}

/// Formats authenticated semantic memory summaries supplied by the decision engine.
pub trait SelectedMemoryFormatter: Sync + Send {
    fn format_context(&'_ self, summaries: &'_ [&'_ str]) -> anyhow::Result<String>;
}

/// Bounded hits and redacted prompt text produced by [`load_selected_memory`].
pub(crate) struct LoadedSelectedMemory {
    pub(crate) hits: Vec<crate::memory::traits::DecisionMemoryHit>,
    pub(crate) context: String,
}

pub(crate) async fn load_selected_memory(
    loader: &dyn MemoryLoader,
    backend: &dyn Memory,
    input: &str,
    scope: &crate::memory::principal::MemoryWriteContext,
    session: &str,
    deadline: std::time::Instant,
    exclusion: (Option<&str>, Option<&str>),
) -> anyhow::Result<LoadedSelectedMemory> {
    anyhow::ensure!(
        scope.workspace_id.as_deref().is_some_and(|id| !id.trim().is_empty())
            && scope.owner_id.as_deref().is_some_and(|id| !id.trim().is_empty()),
        "selected custom retrieval requires source workspace and owner"
    );
    let view = SelectedMemoryView {
        backend,
        scope,
        session,
        deadline,
        excluded_key: exclusion.0,
        excluded_event: exclusion.1,
        calls: std::sync::atomic::AtomicUsize::new(0),
        reserved: std::sync::atomic::AtomicUsize::new(0),
        hits: parking_lot::Mutex::new(Vec::new()),
    };
    anyhow::ensure!(
        std::time::Instant::now() < deadline,
        "selected custom retrieval deadline expired"
    );
    let context = tokio::time::timeout_at(
        tokio::time::Instant::from_std(deadline),
        loader.load_context(&view, input),
    )
    .await
    .map_err(|_| anyhow::anyhow!("selected custom retrieval deadline expired"))??;
    anyhow::ensure!(
        std::time::Instant::now() < deadline,
        "selected custom retrieval deadline expired"
    );
    anyhow::ensure!(
        context.len() <= 5 * 256 * 4 && context.chars().count() <= 5 * 256,
        "selected custom retrieval context exceeds bounds"
    );
    let context = crate::security::redaction::redact_secrets(&context);
    anyhow::ensure!(
        context.len() <= 5 * 256 * 4 && context.chars().count() <= 5 * 256,
        "redacted custom retrieval context exceeds bounds"
    );
    anyhow::ensure!(
        crate::tokens::count::count_tokens_with_source(&context).tokens <= 2048,
        "selected custom retrieval context exceeds token bounds"
    );
    anyhow::ensure!(
        std::time::Instant::now() < deadline,
        "selected custom retrieval deadline expired"
    );
    let hits = view.hits.into_inner();
    anyhow::ensure!(
        context.is_empty() || !hits.is_empty(),
        "custom retrieval context requires actual bounded Memory hits"
    );
    Ok(LoadedSelectedMemory { hits, context })
}

struct SelectedMemoryView<'a> {
    backend: &'a dyn Memory,
    scope: &'a crate::memory::principal::MemoryWriteContext,
    session: &'a str,
    deadline: std::time::Instant,
    excluded_key: Option<&'a str>,
    excluded_event: Option<&'a str>,
    calls: std::sync::atomic::AtomicUsize,
    reserved: std::sync::atomic::AtomicUsize,
    hits: parking_lot::Mutex<Vec<crate::memory::traits::DecisionMemoryHit>>,
}

#[prx_async_trait]
impl Memory for SelectedMemoryView<'_> {
    fn name(&'_ self) -> &'_ str {
        "selected_memory_read"
    }

    async fn recall(
        &self,
        query: &str,
        limit: usize,
        session_id: Option<&str>,
    ) -> anyhow::Result<Vec<crate::memory::MemoryEntry>> {
        use std::sync::atomic::Ordering;
        anyhow::ensure!(
            query.len() <= 1024 && (1..=5).contains(&limit),
            "custom retrieval query or limit exceeds bounds"
        );
        if let Some(session) = session_id {
            anyhow::ensure!(
                session == self.session,
                "custom retrieval cannot select another session"
            );
        }
        anyhow::ensure!(
            std::time::Instant::now() < self.deadline,
            "selected custom retrieval deadline expired"
        );
        self.calls
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                (used < 5).then_some(used + 1)
            })
            .map_err(|_| anyhow::anyhow!("custom retrieval read count exceeds bounds"))?;
        self.reserved
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(limit).filter(|total| *total <= 5)
            })
            .map_err(|_| anyhow::anyhow!("custom retrieval total hit limit exceeded"))?;
        let mut hits = tokio::time::timeout_at(
            tokio::time::Instant::from_std(self.deadline),
            self.backend
                .retrieve_decision_memory(query, u8::try_from(limit)?, self.scope, session_id, self.deadline),
        )
        .await
        .map_err(|_| anyhow::anyhow!("selected custom retrieval deadline expired"))??;
        anyhow::ensure!(
            hits.len() <= limit
                && hits.iter().all(|hit| hit.id.len() <= 128
                    && hit.key.len() <= 1024
                    && hit.category.to_string().len() <= 128
                    && hit.session_id.as_ref().is_none_or(|id| id.len() <= 512)
                    && session_id.is_none_or(|session| hit.session_id.as_deref() == Some(session))
                    && hit.content.len() <= 4096
                    && hit.created_at.len() <= 64
                    && hit.source_event_id.as_ref().is_none_or(|id| id.len() <= 128)),
            "selected Memory backend exceeded its result contract"
        );
        let base_read = crate::memory::active_view::current().is_none();
        hits.retain(|hit| {
            !(base_read && crate::memory::is_ramflux_scoped_key(&hit.key))
                && self.excluded_key != Some(hit.key.as_str())
                && (self.excluded_event.is_none() || hit.source_event_id.as_deref() != self.excluded_event)
                && !hit.content.trim().is_empty()
        });
        self.reserved.fetch_sub(limit - hits.len(), Ordering::AcqRel);
        let entries = hits
            .iter()
            .map(|hit| crate::memory::MemoryEntry {
                origin: crate::memory::traits::MemoryEntryOrigin::Stored,
                source_event_id: hit.source_event_id.clone(),
                id: hit.id.clone(),
                key: hit.key.clone(),
                content: hit.content.clone(),
                category: hit.category.clone(),
                timestamp: hit.created_at.clone(),
                session_id: hit.session_id.clone(),
                score: Option::None,
                tags: Option::None,
                access_count: Option::None,
                useful_count: Option::None,
                source: Option::None,
                source_confidence: Option::None,
                verification_status: Option::None,
                lifecycle_state: Option::None,
                compressed_from: Option::None,
            })
            .collect();
        self.hits.lock().extend(hits);
        Ok(entries)
    }

    async fn store(&self, _: &str, _: &str, _: crate::memory::MemoryCategory, _: Option<&str>) -> anyhow::Result<()> {
        anyhow::bail!("custom retrieval Memory view is read-only")
    }
    async fn get(&self, _: &str) -> anyhow::Result<Option<crate::memory::MemoryEntry>> {
        anyhow::bail!("custom retrieval get requires migration to bounded recall")
    }
    async fn list(
        &self,
        _: Option<&crate::memory::MemoryCategory>,
        _: Option<&str>,
    ) -> anyhow::Result<Vec<crate::memory::MemoryEntry>> {
        anyhow::bail!("custom retrieval list requires migration to bounded recall")
    }
    async fn forget(&self, _: &str) -> anyhow::Result<bool> {
        anyhow::bail!("custom retrieval Memory view is read-only")
    }
    async fn count(&'_ self) -> anyhow::Result<usize> {
        anyhow::bail!("custom retrieval count is outside the selected read")
    }
    async fn forgotten_token_digests(
        &self,
        workspace_id: &str,
        owner_id: Option<&str>,
    ) -> anyhow::Result<std::collections::HashSet<String>> {
        self.backend.forgotten_token_digests(workspace_id, owner_id).await
    }
    async fn recall_with_context(
        &'_ self,
        query: &'_ str,
        limit: usize,
        session_id: Option<&'_ str>,
        context: Option<&'_ MemoryWriteContext>,
    ) -> anyhow::Result<std::vec::Vec<MemoryEntry>> {
        let _ = (query, limit, session_id, context);
        anyhow::bail!("custom retrieval recall_with_context is outside bounded recall; migration required")
    }
    async fn recall_with_context_mode(
        &'_ self,
        query: &'_ str,
        limit: usize,
        session_id: Option<&'_ str>,
        context: Option<&'_ MemoryWriteContext>,
        mode: MemoryReadMode,
    ) -> anyhow::Result<std::vec::Vec<MemoryEntry>> {
        let _ = (query, limit, session_id, context, mode);
        anyhow::bail!("custom retrieval recall_with_context_mode is outside bounded recall; migration required")
    }
    async fn get_with_context(
        &self,
        key: &str,
        context: Option<&MemoryWriteContext>,
    ) -> anyhow::Result<Option<MemoryEntry>> {
        let _ = (key, context);
        anyhow::bail!("custom retrieval get_with_context is outside bounded recall; migration required")
    }
    async fn get_with_context_mode(
        &self,
        key: &str,
        context: Option<&MemoryWriteContext>,
        mode: MemoryReadMode,
    ) -> anyhow::Result<Option<MemoryEntry>> {
        let _ = (key, context, mode);
        anyhow::bail!("custom retrieval get_with_context_mode is outside bounded recall; migration required")
    }
    async fn forget_with_context(&self, key: &str, context: Option<&MemoryWriteContext>) -> anyhow::Result<bool> {
        let _ = (key, context);
        anyhow::bail!("custom retrieval forget_with_context is outside bounded recall; migration required")
    }
    async fn list_owner_ids(
        &self,
        category: &MemoryCategory,
    ) -> anyhow::Result<Option<std::collections::HashMap<String, Option<String>>>> {
        let _ = (category,);
        anyhow::bail!("custom retrieval list_owner_ids is outside bounded recall; migration required")
    }
    async fn mirror_operator_write(&self, key: &str, content: &str, category: &MemoryCategory) -> anyhow::Result<()> {
        let _ = (key, content, category);
        anyhow::bail!("custom retrieval mirror_operator_write is outside bounded recall; migration required")
    }
    async fn increment_useful_count(&self, id: &str) -> anyhow::Result<()> {
        let _ = (id,);
        anyhow::bail!("custom retrieval increment_useful_count is outside bounded recall; migration required")
    }
    async fn reindex(&self) -> anyhow::Result<usize> {
        anyhow::bail!("custom retrieval reindex is outside bounded recall; migration required")
    }
    async fn upsert_chat_profile_metadata(
        &self,
        channel: &str,
        chat_id: &str,
        chat_kind: &str,
        title: Option<&str>,
    ) -> anyhow::Result<()> {
        let _ = (channel, chat_id, chat_kind, title);
        anyhow::bail!("custom retrieval upsert_chat_profile_metadata is outside bounded recall; migration required")
    }
    async fn get_chat_profile(&self, channel: &str, chat_id: &str) -> anyhow::Result<Option<ChatProfile>> {
        let _ = (channel, chat_id);
        anyhow::bail!("custom retrieval get_chat_profile is outside bounded recall; migration required")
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
        agent_partition: Option<&crate::memory::AgentPartition>,
    ) -> anyhow::Result<()> {
        let _ = (
            session_key,
            channel,
            sender,
            role,
            content,
            timestamp,
            message_id,
            owner_id,
            agent_partition,
        );
        anyhow::bail!("custom retrieval append_conversation_turn is outside bounded recall; migration required")
    }
    async fn list_conversation_sessions(
        &self,
        limit: usize,
        offset: usize,
        channel: Option<&str>,
    ) -> anyhow::Result<Vec<ConversationSessionSummary>> {
        let _ = (limit, offset, channel);
        anyhow::bail!("custom retrieval list_conversation_sessions is outside bounded recall; migration required")
    }
    async fn get_conversation_session(&self, session_key: &str) -> anyhow::Result<Option<ConversationSessionSummary>> {
        let _ = (session_key,);
        anyhow::bail!("custom retrieval get_conversation_session is outside bounded recall; migration required")
    }
    async fn list_conversation_turns(
        &self,
        principal: &MemoryPrincipal,
        session_key: &str,
        limit: usize,
        offset: usize,
    ) -> anyhow::Result<Vec<ConversationTurn>> {
        let _ = (principal, session_key, limit, offset);
        anyhow::bail!("custom retrieval list_conversation_turns is outside bounded recall; migration required")
    }
    async fn load_recent_conversation_histories(
        &self,
        principal: &MemoryPrincipal,
        max_turns_per_session: usize,
        max_sessions: usize,
    ) -> anyhow::Result<HashMap<String, Vec<ConversationTurn>>> {
        let _ = (principal, max_turns_per_session, max_sessions);
        anyhow::bail!(
            "custom retrieval load_recent_conversation_histories is outside bounded recall; migration required"
        )
    }
    async fn find_message_event_by_idempotency_key(
        &self,
        workspace_id: &str,
        idempotency_key: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        let _ = (workspace_id, idempotency_key);
        anyhow::bail!(
            "custom retrieval find_message_event_by_idempotency_key is outside bounded recall; migration required"
        )
    }
    fn supports_document_ingest(&self) -> bool {
        false
    }
    async fn health_check(&'_ self) -> bool {
        std::time::Instant::now() < self.deadline
    }
}

const DEFAULT_RECALL_LIMIT: usize = 5;
const DEFAULT_SCORE_FLOOR: f64 = 0.4;
const MEMORY_CONTEXT_HEADER: &str = "[Memory context]\n";

mod loader {
    /// Standard [`super::MemoryLoader`] formatting top-k relevant memory entries into bullet lines.
    pub struct StandardMemoryLoader {
        pub(super) max_items: usize,
        pub(super) score_floor: f64,
    }
}

pub use self::loader::StandardMemoryLoader as DefaultMemoryLoader;

impl Default for loader::StandardMemoryLoader {
    fn r#default() -> Self {
        Self::new(DEFAULT_RECALL_LIMIT, DEFAULT_SCORE_FLOOR)
    }
}

impl loader::StandardMemoryLoader {
    /// Create a loader requesting at least `1` recalled entry and filtering scores below `score_floor`.
    #[must_use]
    pub fn new(limit: usize, score_floor: f64) -> Self {
        let max_items = limit.max(1);
        Self { max_items, score_floor }
    }
}

#[prx_async_trait]
impl MemoryLoader for loader::StandardMemoryLoader {
    async fn load_context(&'_ self, store: &'_ dyn Memory, query_text: &'_ str) -> anyhow::Result<String> {
        let recalled = store.recall(query_text, self.max_items, Option::None).await?;
        let mut rendered_items = String::new();
        for item in recalled {
            let allow_key = !memory::is_assistant_autosave_key(&item.key);
            let allow_score = item.score.is_none_or(|relevance| relevance >= self.score_floor);
            if allow_key && allow_score {
                let _ = writeln!(rendered_items, "- {}: {}", item.key, item.content);
            }
        }
        if rendered_items.is_empty() {
            Ok(String::default())
        } else {
            let mut block = String::with_capacity(MEMORY_CONTEXT_HEADER.len() + rendered_items.len() + 1);
            block.push_str(MEMORY_CONTEXT_HEADER);
            block.push_str(&rendered_items);
            block.push('\n');
            Ok(block)
        }
    }
}

#[cfg(test)] // memory-loader-tests
mod tests {
    use super::*;
    use crate::memory::traits::MemoryEntryOrigin;
    use std::sync::Arc;
    use std::time::Duration;

    struct CannedRecallStore {
        rows: Arc<Vec<MemoryEntry>>,
    }

    impl CannedRecallStore {
        fn with_rows(rows: Vec<MemoryEntry>) -> Self {
            Self { rows: Arc::new(rows) }
        }
    }

    fn make_entry(
        entry_id: &str,
        entry_key: &str,
        body: &str,
        cat: MemoryCategory,
        relevance: Option<f64>,
    ) -> MemoryEntry {
        MemoryEntry {
            origin: MemoryEntryOrigin::Stored,
            source_event_id: Option::None,
            id: String::from(entry_id),
            key: String::from(entry_key),
            content: String::from(body),
            category: cat,
            timestamp: String::from("2026-01-01T00:00:00Z"),
            session_id: Option::None,
            score: relevance,
            tags: Option::None,
            access_count: Option::None,
            useful_count: Option::None,
            source: Option::None,
            source_confidence: Option::None,
            verification_status: Option::None,
            lifecycle_state: Option::None,
            compressed_from: Option::None,
        }
    }

    #[prx_async_trait]
    impl Memory for CannedRecallStore {
        fn name(&'_ self) -> &'_ str {
            "canned-recall-store"
        }

        async fn store(&'_ self, _: &'_ str, _: &'_ str, _: MemoryCategory, _: Option<&'_ str>) -> anyhow::Result<()> {
            Ok(())
        }

        async fn recall(&'_ self, _: &'_ str, max_rows: usize, _: Option<&'_ str>) -> anyhow::Result<Vec<MemoryEntry>> {
            Ok(self.rows.iter().take(max_rows).cloned().collect())
        }

        async fn get(&'_ self, _: &'_ str) -> anyhow::Result<Option<MemoryEntry>> {
            Ok(Option::None)
        }

        async fn list(&'_ self, _: Option<&'_ MemoryCategory>, _: Option<&'_ str>) -> anyhow::Result<Vec<MemoryEntry>> {
            Ok(Vec::new())
        }

        async fn forget(&'_ self, _: &'_ str) -> anyhow::Result<bool> {
            Ok(false)
        }

        async fn count(&'_ self) -> anyhow::Result<usize> {
            Ok(self.rows.len())
        }

        async fn health_check(&'_ self) -> bool {
            true
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn standard_loader_renders_bullet_block_and_omits_autosave_or_low_score_rows() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let single_store = CannedRecallStore::with_rows(vec![make_entry(
                "row-1",
                "k",
                "v",
                MemoryCategory::Conversation,
                Option::None,
            )]);
            let formatted = DefaultMemoryLoader::default()
                .load_context(&single_store, "greeting")
                .await
                .expect("test: load single entry");
            assert!(
                formatted.contains("[Memory context]"),
                "test: header present: {formatted}"
            );
            assert!(formatted.contains("- k: v"), "test: bullet formatted: {formatted}");

            let mixed_store = CannedRecallStore::with_rows(vec![
                make_entry(
                    "row-legacy",
                    "assistant_resp_old",
                    "hallucinated summary",
                    MemoryCategory::Daily,
                    Some(0.99),
                ),
                make_entry(
                    "row-low",
                    "weak_signal",
                    "below threshold",
                    MemoryCategory::Conversation,
                    Some(0.15),
                ),
                make_entry(
                    "row-keep",
                    "operator_pref",
                    "concise technical answers",
                    MemoryCategory::Conversation,
                    Some(0.91),
                ),
            ]);
            let filtered = DefaultMemoryLoader::new(5, 0.4)
                .load_context(&mixed_store, "style")
                .await
                .expect("test: filter recalled rows");
            assert!(
                filtered.contains("operator_pref"),
                "test: retained valid fact: {filtered}"
            );
            assert!(
                !filtered.contains("assistant_resp_old") && !filtered.contains("hallucinated summary"),
                "test: skipped legacy assistant autosave: {filtered}"
            );
            assert!(
                !filtered.contains("weak_signal"),
                "test: skipped sub-threshold score: {filtered}"
            );
        })
        .await
        .expect("test: memory loader deadline");
    }
}
