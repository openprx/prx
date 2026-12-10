//! Disabled memory adapter (`memory.backend = "none"`).

use super::traits::{Memory, MemoryCategory, MemoryEntry};
use anyhow::Result as AnyResult;
use async_trait::async_trait as prx_async_trait;

type EntryList = Vec<MemoryEntry>;
type MaybeEntry = Option<MemoryEntry>;
type Flag = bool;
type UnitOut = AnyResult<()>;

mod adapter {
    /// Stateless null memory adapter that discards writes and yields empty reads.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct DisabledMemoryStore;
}

pub use adapter::DisabledMemoryStore as NoneMemory;

const NONE_BACKEND_ID: &str = "none";

impl adapter::DisabledMemoryStore {
    /// Constructs a stateless [`NoneMemory`] instance.
    #[allow(clippy::use_self)]
    pub const fn new() -> Self {
        adapter::DisabledMemoryStore
    }
}

#[prx_async_trait]
impl Memory for adapter::DisabledMemoryStore {
    fn name(&self) -> &'_ str {
        NONE_BACKEND_ID
    }

    async fn store(&self, _k: &str, _v: &str, _c: MemoryCategory, _s: Option<&str>) -> UnitOut {
        Ok(())
    }

    async fn recall(&self, _q: &str, _lim: usize, _s: Option<&str>) -> AnyResult<EntryList> {
        Ok(EntryList::default())
    }

    async fn get(&self, _entry_key: &str) -> AnyResult<MaybeEntry> {
        let absent: MaybeEntry = None;
        Ok(absent)
    }

    async fn list(&self, _cat: Option<&MemoryCategory>, _s: Option<&str>) -> AnyResult<EntryList> {
        Ok(EntryList::default())
    }

    async fn forget(&self, _entry_key: &str) -> AnyResult<Flag> {
        let deleted = false;
        Ok(deleted)
    }

    async fn count(&self) -> AnyResult<usize> {
        let zero_entries = 0_usize;
        Ok(zero_entries)
    }

    async fn increment_useful_count(&self, _record_id: &str) -> AnyResult<()> {
        Ok(())
    }

    async fn health_check(&self) -> Flag {
        true
    }

    fn supports_document_ingest(&self) -> Flag {
        false
    }
}

#[cfg(all(test, not(doc)))]
mod tests {
    use super::*;
    use crate::memory::{
        CompactionRunInput, DocumentIngestInput, MemoryEventInput, MemoryPrincipal, MemoryVisibility,
        MessageEventInput, RetrievalTraceInput,
    };

    #[tokio::test(flavor = "current_thread")]
    async fn disabled_adapter_discards_writes_and_reports_healthy() {
        let adapter = NoneMemory;

        adapter
            .store("sample-key", "sample-value", MemoryCategory::Core, None)
            .await
            .expect("test: store on disabled memory should succeed");
        adapter
            .increment_useful_count("sample-id")
            .await
            .expect("test: increment_useful_count should succeed");

        let fetched = adapter.get("sample-key").await.expect("test: get should succeed");
        assert!(fetched.is_none(), "disabled memory must never persist entries");

        let recalled = adapter
            .recall("sample", 8, None)
            .await
            .expect("test: recall should succeed");
        assert!(recalled.is_empty(), "disabled memory recall must be empty");

        let listed = adapter.list(None, None).await.expect("test: list should succeed");
        assert!(listed.is_empty(), "disabled memory list must be empty");

        let forgotten = adapter.forget("sample-key").await.expect("test: forget should succeed");
        assert!(!forgotten, "forget on disabled memory must report false");

        let total = adapter.count().await.expect("test: count should succeed");
        assert_eq!(total, 0, "disabled memory count must remain zero");
        assert!(adapter.health_check().await, "disabled memory is always healthy");
        assert!(!adapter.supports_document_ingest());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn memory_fail_fast_fabric_document_retrieval_compaction_defaults() {
        let adapter = NoneMemory;
        let err = adapter
            .append_message_event(MessageEventInput {
                agent_partition: None,
                event_id: None,
                idempotency_key: None,
                workspace_id: "workspace".to_string(),
                owner_id: None,
                source: "test".into(),
                channel: None,
                session_key: None,
                parent_session_key: None,
                run_id: None,
                parent_run_id: None,
                agent_id: None,
                persona_id: None,
                sender: None,
                recipient: None,
                role: "event".to_string(),
                event_type: "router.route_decision".to_string(),
                subject: None,
                goal_id: None,
                causation_event_id: None,
                correlation_id: None,
                attempt_id: None,
                lease_epoch: None,
                config_generation_id: Some(0),
                config_source_revision: None,
                content: "router.route_decision decision_id=test".to_string(),
                raw_payload_json: None,
                visibility: MemoryVisibility::Workspace,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("fabric::append_message_event"));
        assert!(err.to_string().contains("fail_fast"));

        let err = adapter
            .append_memory_event(MemoryEventInput {
                agent_partition: None,
                owner_id: None,
                event_id: None,
                workspace_id: "workspace".to_string(),
                event_type: "memory.test".to_string(),
                subject_table: "message_events".to_string(),
                subject_id: "subject".to_string(),
                session_key: None,
                run_id: None,
                parent_run_id: None,
                agent_id: None,
                persona_id: None,
                visibility: MemoryVisibility::Workspace,
                payload_json: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("fabric::append_memory_event"));

        let err = adapter
            .ingest_document(DocumentIngestInput {
                agent_partition: None,
                document_id: None,
                workspace_id: "workspace".to_string(),
                owner_id: None,
                topic_id: None,
                task_id: None,
                source_message_event_id: None,
                source_kind: "test".to_string(),
                source_uri: None,
                title: None,
                content: "document".to_string(),
                mime_type: Some("text/plain".to_string()),
                visibility: MemoryVisibility::Workspace,
                metadata_json: None,
                session_key: None,
                agent_id: None,
                persona_id: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("document::ingest_document"));

        let principal = MemoryPrincipal {
            require_owner_match: false,
            workspace_id: "workspace".to_string(),
            agent_id: None,
            persona_id: None,
            session_key: None,
            channel: None,
            sender: None,
            owner_id: None,
            legacy_session_key: None,
            agent_partition: None,
        };
        let err = adapter
            .search_document_chunks(&principal, "document", 5)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("document::search_document_chunks"));

        let err = adapter
            .append_retrieval_trace(RetrievalTraceInput {
                agent_partition: None,
                trace_id: None,
                workspace_id: "workspace".to_string(),
                owner_id: None,
                session_key: None,
                agent_id: None,
                persona_id: None,
                source: "test".to_string(),
                query: "document".to_string(),
                candidate_count: 0,
                selected_count: 0,
                dropped_count: 0,
                budget_tokens: Some(0),
                selected_json: Some("[]".to_string()),
                dropped_json: Some("[]".to_string()),
                payload_json: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("retrieval::append_retrieval_trace"));

        let err = adapter
            .append_compaction_run(CompactionRunInput {
                agent_partition: None,
                run_id: None,
                workspace_id: "workspace".to_string(),
                owner_id: None,
                session_key: None,
                agent_id: None,
                persona_id: None,
                trigger: "test".to_string(),
                mode: "test".to_string(),
                source_message_count: 0,
                source_token_estimate: 0,
                summary: "summary".to_string(),
                summary_memory_key: None,
                source_event_ids_json: None,
                source_event_range_json: None,
                source_document_refs_json: None,
                fidelity_status: "unchecked".to_string(),
                payload_json: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("compaction::append_compaction_run"));
    }
}
