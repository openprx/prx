#![cfg(test)]
#![allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::disallowed_types,
    clippy::disallowed_methods,
    clippy::needless_collect,
    clippy::unreadable_literal
)]

use super::*;
use crate::agent::context_preflight::preflight_context_budget_before_provider_call;
use crate::agent::document_ingest::DocumentIngestRuntime;
use crate::agent::history::build_native_assistant_history;
use crate::agent::turn_contracts::ScopeContext;
use crate::agent::turn_tests::{
    ScriptedProvider, first_orphan_tool_index, tool_roundtrip_history_fixture,
    tool_roundtrip_history_fixture_with_tools,
};
use crate::memory::{
    DocumentIngestInput, DocumentRecord, Memory, MemoryCategory, MemoryEntry, MemoryFabric, MemoryPrincipal,
    MessageEvent, MessageEventInput, SqliteMemory,
};
use crate::providers::{ChatMessage, ToolCall};
use crate::runtime::envelope::RuntimeEnvelope;
use async_trait::async_trait;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tempfile::TempDir;

/// A `Memory` decorator whose `append_message_event` refuses while
/// `refusing` is set. Used to prove that a turn does not *claim* a
/// degradation event it never managed to write.
struct RefusingEventMemory {
    inner: Arc<dyn Memory>,
    refusing: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl Memory for RefusingEventMemory {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn supports_document_ingest(&self) -> bool {
        self.inner.supports_document_ingest()
    }
    async fn ingest_document(&self, input: DocumentIngestInput) -> anyhow::Result<DocumentRecord> {
        self.inner.ingest_document(input).await
    }
    async fn store(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        self.inner.store(key, content, category, session_id).await
    }
    async fn recall(&self, query: &str, limit: usize, session_id: Option<&str>) -> anyhow::Result<Vec<MemoryEntry>> {
        self.inner.recall(query, limit, session_id).await
    }
    async fn get(&self, key: &str) -> anyhow::Result<Option<MemoryEntry>> {
        self.inner.get(key).await
    }
    async fn list(
        &self,
        category: Option<&MemoryCategory>,
        session_id: Option<&str>,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        self.inner.list(category, session_id).await
    }
    async fn forget(&self, key: &str) -> anyhow::Result<bool> {
        self.inner.forget(key).await
    }
    async fn count(&self) -> anyhow::Result<usize> {
        self.inner.count().await
    }
    async fn health_check(&self) -> bool {
        self.inner.health_check().await
    }
    async fn append_message_event(&self, input: MessageEventInput) -> anyhow::Result<MessageEvent> {
        if self.refusing.load(Ordering::SeqCst) {
            anyhow::bail!("forced message-event backend failure")
        }
        self.inner.append_message_event(input).await
    }
    async fn list_message_events_recent(
        &self,
        principal: &MemoryPrincipal,
        limit: usize,
    ) -> anyhow::Result<Vec<MessageEvent>> {
        self.inner.list_message_events_recent(principal, limit).await
    }
    async fn find_message_event_by_idempotency_key(
        &self,
        workspace_id: &str,
        idempotency_key: &str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        self.inner
            .find_message_event_by_idempotency_key(workspace_id, idempotency_key)
            .await
    }
}

#[test]
fn apply_compaction_summary_replaces_old_segment() {
    let mut history = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("old 1"),
        ChatMessage::assistant("old 2"),
        ChatMessage::user("recent 1"),
        ChatMessage::assistant("recent 2"),
    ];

    apply_compaction_summary(&mut history, 1, 3, "- user prefers concise replies");

    assert_eq!(history.len(), 4);
    assert!(history[1].content.contains("Compaction summary"));
    assert!(history[2].content.contains("recent 1"));
    assert!(history[3].content.contains("recent 2"));
}

#[test]
fn compaction_trigger_limit_respects_reserve_tokens() {
    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 100,
        max_context_tokens: 500,
        ..crate::config::AgentCompactionConfig::default()
    };
    assert_eq!(compaction_trigger_limit(&config), Some(400));
}

#[tokio::test]
async fn configurable_context_switch_emits_exact_handoff_without_summary() {
    let temp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(temp.path()).unwrap());
    let envelope = RuntimeEnvelope::agent("workspace-switch", "run-switch");
    let audit = DocumentIngestRuntime::from_envelope(Arc::clone(&memory), &envelope);
    let fabric = MemoryFabric::new(Arc::clone(&memory), "workspace-switch");
    let provider = ScriptedProvider::from_text_responses(vec!["MODEL_SUMMARY_MUST_NOT_RUN"]);
    let mut history = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("old user ".repeat(120)),
        ChatMessage::assistant("old assistant ".repeat(120)),
        ChatMessage::user("pending user ".repeat(120)),
        ChatMessage::assistant("recent assistant"),
    ];
    let mut persisted_ids = Vec::new();
    for (index, message) in history.iter().skip(1).enumerate() {
        let event = if message.role == "user" {
            fabric
                .record_inbound_user_message(
                    envelope.message_scope(),
                    message.content.clone(),
                    Some(format!("switch-source-{index}")),
                    None,
                )
                .await
                .unwrap()
        } else {
            fabric
                .record_assistant_message(envelope.message_scope(), message.content.clone())
                .await
                .unwrap()
        };
        persisted_ids.push(event.event_id);
    }
    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 1,
        keep_recent_messages: 1,
        max_context_tokens: 50,
        max_context_tokens_explicit: true,
    };

    let compacted =
        apply_configurable_compaction(&mut history, &provider, "model", &config, Some(&audit), "test_switch")
            .await
            .unwrap();

    assert!(compacted);
    let handoff = history
        .iter()
        .find(|message| message.content.contains("[context_handoff]"))
        .expect("handoff note must replace cold history");
    assert!(!handoff.content.contains("MODEL_SUMMARY_MUST_NOT_RUN"));
    assert!(!history.iter().any(|message| message.content.contains("Memory flush")));
    // The fold ends at the live request (0907335a6): the two older turns are
    // referenced, the pending user message stays in the window word for word.
    for event_id in persisted_ids.iter().take(2) {
        assert!(
            handoff.content.contains(event_id),
            "the handoff must reference the folded row {event_id}"
        );
    }
    let pending_id = persisted_ids.get(2).expect("test: the pending user row");
    assert!(
        !handoff.content.contains(pending_id.as_str()),
        "the live request is never folded into the handoff"
    );
    assert!(
        history
            .iter()
            .any(|message| message.role == "user" && message.content == "pending user ".repeat(120)),
        "the live request stays in the window"
    );
    assert!(history.iter().any(|message| message.content == "recent assistant"));

    let events = memory
        .list_message_events_recent(&envelope.memory_principal(), 20)
        .await
        .unwrap();
    let switch_event = events
        .iter()
        .find(|event| event.event_type == "context.switch.created")
        .expect("context switch must be durably observable");
    assert!(
        switch_event
            .raw_payload_json
            .as_deref()
            .is_some_and(|payload| payload.contains("transcript_history_lookup"))
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "message.created")
            .count(),
        4,
        "hard switch must not rewrite or delete durable transcript events"
    );
}

#[tokio::test]
async fn configurable_context_switch_can_roll_over_repeatedly_with_generation_lineage() {
    let temp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(temp.path()).unwrap());
    let envelope = RuntimeEnvelope::agent("workspace-repeat-switch", "run-repeat-switch");
    let audit = DocumentIngestRuntime::from_envelope(Arc::clone(&memory), &envelope);
    let fabric = MemoryFabric::new(Arc::clone(&memory), "workspace-repeat-switch");
    let provider = ScriptedProvider::from_text_responses(vec!["unused"]);
    let mut history = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("first old user ".repeat(120)),
        ChatMessage::assistant("first old assistant ".repeat(120)),
        ChatMessage::user("first pending user ".repeat(120)),
        ChatMessage::assistant("first retained assistant"),
    ];
    for (index, message) in history.iter().skip(1).enumerate() {
        if message.role == "user" {
            fabric
                .record_inbound_user_message(
                    envelope.message_scope(),
                    message.content.clone(),
                    Some(format!("repeat-switch-source-{index}")),
                    None,
                )
                .await
                .unwrap();
        } else {
            fabric
                .record_assistant_message(envelope.message_scope(), message.content.clone())
                .await
                .unwrap();
        }
    }
    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 1,
        keep_recent_messages: 1,
        max_context_tokens: 50,
        max_context_tokens_explicit: true,
    };

    assert!(
        apply_configurable_compaction(&mut history, &provider, "model", &config, Some(&audit), "first")
            .await
            .unwrap()
    );
    let first_note = history
        .iter()
        .find(|message| is_context_handoff_message(message))
        .and_then(|message| message.content.strip_prefix(CONTEXT_HANDOFF_START))
        .and_then(|content| content.strip_suffix(CONTEXT_HANDOFF_END))
        .and_then(|json| serde_json::from_str::<serde_json::Value>(json.trim()).ok())
        .expect("first handoff note");
    let first_handoff_id = first_note
        .get("handoff_event_id")
        .and_then(serde_json::Value::as_str)
        .unwrap()
        .to_string();
    assert_eq!(
        first_note.get("to_generation").and_then(serde_json::Value::as_u64),
        Some(1)
    );

    let second_user = ChatMessage::user("second old user ".repeat(120));
    fabric
        .record_inbound_user_message(
            envelope.message_scope(),
            second_user.content.clone(),
            Some("repeat-switch-second-user".into()),
            None,
        )
        .await
        .unwrap();
    history.push(second_user);
    let second_assistant = ChatMessage::assistant("second retained assistant");
    fabric
        .record_assistant_message(envelope.message_scope(), second_assistant.content.clone())
        .await
        .unwrap();
    history.push(second_assistant);

    // The second rollover is the next admitted turn: its automatic switch budget
    // is fresh, so it builds on its own runtime rather than the spent one.
    let next_turn_audit = DocumentIngestRuntime::from_envelope(Arc::clone(&memory), &envelope);
    assert!(
        apply_configurable_compaction(
            &mut history,
            &provider,
            "model",
            &config,
            Some(&next_turn_audit),
            "second"
        )
        .await
        .unwrap(),
        "a prior handoff must remain exact provenance for the next rollover"
    );
    let second_note = history
        .iter()
        .find(|message| is_context_handoff_message(message))
        .and_then(|message| message.content.strip_prefix(CONTEXT_HANDOFF_START))
        .and_then(|content| content.strip_suffix(CONTEXT_HANDOFF_END))
        .and_then(|json| serde_json::from_str::<serde_json::Value>(json.trim()).ok())
        .expect("second handoff note");
    assert_eq!(
        second_note.get("from_generation").and_then(serde_json::Value::as_u64),
        Some(1)
    );
    assert_eq!(
        second_note.get("to_generation").and_then(serde_json::Value::as_u64),
        Some(2)
    );
    assert_eq!(
        second_note
            .get("parent_handoff_event_id")
            .and_then(serde_json::Value::as_str),
        Some(first_handoff_id.as_str())
    );

    let events = memory
        .list_message_events_recent(&envelope.memory_principal(), 30)
        .await
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "context.switch.created")
            .count(),
        2
    );
}

#[tokio::test]
async fn configurable_context_switch_fails_closed_without_exact_provenance() {
    let provider = ScriptedProvider::from_text_responses(vec!["unused"]);
    let mut history = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("old user ".repeat(120)),
        ChatMessage::assistant("old assistant ".repeat(120)),
        ChatMessage::user("recent user"),
    ];
    let before = history
        .iter()
        .map(|message| (message.role.clone(), message.content.clone()))
        .collect::<Vec<_>>();
    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 1,
        keep_recent_messages: 1,
        max_context_tokens: 50,
        max_context_tokens_explicit: true,
    };

    let compacted = apply_configurable_compaction(&mut history, &provider, "model", &config, None, "test")
        .await
        .unwrap();

    assert!(!compacted);
    assert_eq!(
        history
            .iter()
            .map(|message| (message.role.clone(), message.content.clone()))
            .collect::<Vec<_>>(),
        before
    );
}

/// Persist exactly what the runtime persists: user turns and final assistant
/// answers. Tool results and the assistant envelope that requested them
/// never become their own `message.created` event.
async fn persist_durable_transcript(
    fabric: &MemoryFabric,
    envelope: &RuntimeEnvelope,
    history: &[ChatMessage],
) -> Vec<String> {
    let mut event_ids = Vec::new();
    for (index, message) in history.iter().enumerate().skip(1) {
        if is_tool_roundtrip_companion(message) {
            continue;
        }
        let event = if message.role == "user" {
            fabric
                .record_inbound_user_message(
                    envelope.message_scope(),
                    message.content.clone(),
                    Some(format!("tool-roundtrip-source-{index}")),
                    None,
                )
                .await
                .unwrap()
        } else {
            fabric
                .record_assistant_message(envelope.message_scope(), message.content.clone())
                .await
                .unwrap()
        };
        event_ids.push(event.event_id);
    }
    event_ids
}

/// The folded-round-trip statistics are computed from the cold window alone,
/// so they stay honest for both native and prompt-mode transcripts.
#[test]
fn folded_tool_roundtrips_counts_requests_and_names_their_tools() {
    let mut window = tool_roundtrip_history_fixture_with_tools(3, &["shell", "file_read"]);
    // Prompt mode has no assistant envelope: the `[Tool results]` block is
    // the only companion, and it is a round-trip of its own.
    window.push(ChatMessage::user(format!(
        "{} web_search output",
        crate::agent::turn_contracts::TOOL_RESULTS_PREFIX
    )));
    let companions = shape_companions(&window);
    let folded = folded_tool_roundtrips(&window, RoundCompanions::Marked(&companions));
    assert_eq!(
        folded.count, 4,
        "three native envelopes plus one prompt-mode results block"
    );
    assert_eq!(folded.tools, vec!["shell".to_string(), "file_read".to_string()]);
    let notice = format_folded_tool_roundtrips_notice(&folded);
    assert!(
        notice.contains("4 tool round-trips (tools: shell, file_read)"),
        "notice must state the count and the tools: {notice}"
    );
    assert!(
        notice.contains("not recoverable in this window"),
        "notice must say the folded output cannot be looked up: {notice}"
    );

    let plain = [ChatMessage::user("plain"), ChatMessage::assistant("plain")];
    let empty = folded_tool_roundtrips(&plain, RoundCompanions::Marked(&shape_companions(&plain)));
    assert_eq!(empty, FoldedToolRoundtrips::default());
    assert_eq!(
        format_folded_tool_roundtrips_notice(&empty),
        "no tool round-trips were folded into this handoff"
    );
}

/// A `switch` handoff is a pointer list, and tool round-trips have no events
/// to point at. The note therefore has to say how much verbatim tool traffic
/// the window is losing and which tools produced it — without that line the
/// note reads as an exact transfer of a window that is half gone.
#[tokio::test]
async fn switch_handoff_states_how_many_tool_roundtrips_it_folded() {
    let temp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(temp.path()).unwrap());
    let envelope = RuntimeEnvelope::agent("workspace-folded-stats", "run-folded-stats");
    let audit = DocumentIngestRuntime::from_envelope(Arc::clone(&memory), &envelope);
    let fabric = MemoryFabric::new(Arc::clone(&memory), "workspace-folded-stats");
    let provider = ScriptedProvider::from_text_responses(vec!["MODEL_SUMMARY_MUST_NOT_RUN"]);
    let mut history = tool_roundtrip_history_fixture_with_tools(10, &["shell", "file_read"]);
    assert_eq!(history.len(), 41, "fixture must cross the cold-window threshold");
    persist_durable_transcript(&fabric, &envelope, &history).await;

    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 1,
        keep_recent_messages: 2,
        max_context_tokens: 50,
        max_context_tokens_explicit: true,
    };
    let compacted = apply_configurable_compaction(
        &mut history,
        &provider,
        "model",
        &config,
        Some(&audit),
        "test_folded_stats",
    )
    .await
    .expect("a switch over tool round-trips must not error");
    assert!(compacted, "switch must compact the tool-bearing session");

    let handoff = history
        .iter()
        .find(|message| message.content.contains("[context_handoff]"))
        .expect("handoff note must replace the cold window");
    // The cold window is messages 1..37 — nine complete round-trips — so the
    // statistics have to report nine, not the ten the fixture built.
    assert!(
        handoff.content.contains("\"count\":9"),
        "handoff must count the folded round-trips: {}",
        handoff.content
    );
    assert!(
        handoff
            .content
            .contains("9 tool round-trips (tools: shell, file_read) were folded"),
        "handoff must name the tools whose output is gone: {}",
        handoff.content
    );
    assert!(
        handoff.content.contains("not recoverable in this window"),
        "handoff must not read as an exact transfer: {}",
        handoff.content
    );
}

#[tokio::test]
async fn context_switch_resolves_provenance_across_tool_roundtrips() {
    let temp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(temp.path()).unwrap());
    let envelope = RuntimeEnvelope::agent("workspace-tool-switch", "run-tool-switch");
    let audit = DocumentIngestRuntime::from_envelope(Arc::clone(&memory), &envelope);
    let fabric = MemoryFabric::new(Arc::clone(&memory), "workspace-tool-switch");
    let provider = ScriptedProvider::from_text_responses(vec!["MODEL_SUMMARY_MUST_NOT_RUN"]);
    let mut history = tool_roundtrip_history_fixture(10);
    assert_eq!(history.len(), 41, "fixture must cross the cold-window threshold");
    assert_eq!(
        history.iter().filter(|message| message.role == "tool").count(),
        10,
        "fixture must carry real tool round-trips"
    );
    let persisted_ids = persist_durable_transcript(&fabric, &envelope, &history).await;
    assert_eq!(persisted_ids.len(), 20);

    // keep_recent_messages = 2 deliberately lands the retained window on the
    // tool result of the last round, so the boundary has to walk back past
    // the assistant envelope that requested it.
    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 1,
        keep_recent_messages: 2,
        max_context_tokens: 50,
        max_context_tokens_explicit: true,
    };

    let cold_window = history.get(1..37).expect("cold window slice").to_vec();
    let companions = shape_companions(&cold_window);
    let provenance = resolve_compaction_event_provenance(
        &*memory,
        envelope.memory_principal(),
        &cold_window,
        RoundCompanions::Marked(&companions),
    )
    .await
    .unwrap()
    .expect("tool round-trips must not make provenance unresolvable");
    assert_eq!(
        provenance.source_event_ids.len(),
        18,
        "every durable cold message must map to exactly one event"
    );
    assert_eq!(
        provenance.companion_message_count, 18,
        "tool envelopes and results are folded into their assistant turn"
    );

    let before_len = history.len();
    let compacted = apply_configurable_compaction(
        &mut history,
        &provider,
        "model",
        &config,
        Some(&audit),
        "test_tool_switch",
    )
    .await
    .expect("a switch over tool round-trips must not error");
    assert!(compacted, "switch must actually compact a tool-bearing session");
    assert!(
        history.len() <= 6 && history.len() < before_len / 4,
        "hot window must shrink sharply, got {} from {before_len}",
        history.len()
    );
    assert_eq!(
        first_orphan_tool_index(&history),
        None,
        "compaction must never leave a tool result without its requesting assistant message"
    );
    assert!(
        history.iter().any(|message| message.role == "tool"),
        "the most recent tool round-trip must survive intact"
    );
    assert!(
        history.iter().any(|message| message.content.contains("result 9")),
        "the newest tool result must be retained verbatim"
    );
    let handoff = history
        .iter()
        .find(|message| message.content.contains("[context_handoff]"))
        .expect("handoff note must replace the cold window");
    assert!(!handoff.content.contains("MODEL_SUMMARY_MUST_NOT_RUN"));
    assert!(
        handoff.content.contains("\"unpersisted_companion_count\":18"),
        "handoff note must disclose how many messages are covered by their assistant turn"
    );
    for event_id in persisted_ids.iter().take(18) {
        assert!(
            handoff.content.contains(event_id),
            "handoff must reference every durable cold event"
        );
    }

    let events = memory
        .list_message_events_recent(&envelope.memory_principal(), 64)
        .await
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "context.switch.created")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == CONTEXT_COMPACTION_DEGRADED_EVENT_TYPE)
            .count(),
        0,
        "an exact switch must not report a degradation"
    );
}

#[tokio::test]
async fn context_switch_preflight_degrades_to_trim_instead_of_failing_the_turn() {
    let temp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(temp.path()).unwrap());
    let envelope = RuntimeEnvelope::agent("workspace-tool-degrade", "run-tool-degrade");
    let audit = DocumentIngestRuntime::from_envelope(Arc::clone(&memory), &envelope);
    let provider = ScriptedProvider::from_text_responses(vec!["MODEL_SUMMARY_MUST_NOT_RUN"]);
    // No durable transcript at all: provenance cannot be exact, which used to
    // abort every turn of this session with a non-retryable error.
    let mut history = tool_roundtrip_history_fixture(10);
    let before_len = history.len();
    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 1,
        keep_recent_messages: 2,
        max_context_tokens: 400,
        max_context_tokens_explicit: true,
    };

    let budget = preflight_context_budget_before_provider_call(
        &mut history,
        &provider,
        "model",
        &config,
        crate::agent::turn_context::RequestToolMeasurement::NONE,
        Some(&audit),
        "test_tool_degrade",
    )
    .await
    .expect("switch must degrade, not fail the turn");

    assert!(!budget.over_hard_limit, "the turn must continue under the hard limit");
    assert!(
        history.len() < before_len,
        "the lossy fallback must actually shrink history"
    );
    assert_eq!(
        first_orphan_tool_index(&history),
        None,
        "the lossy fallback must not leave an orphan tool result either"
    );

    let events = memory
        .list_message_events_recent(&envelope.memory_principal(), 64)
        .await
        .unwrap();
    let degraded = events
        .iter()
        .find(|event| event.event_type == CONTEXT_COMPACTION_DEGRADED_EVENT_TYPE)
        .expect("the downgrade must be durably observable");
    assert!(
        degraded
            .raw_payload_json
            .as_deref()
            .is_some_and(|payload| payload.contains("handoff_unavailable") && payload.contains("token_aware_trim")),
        "degradation event must name the reason and the fallback"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "context.switch.created")
            .count(),
        0,
        "a degraded rollover must not leave an orphan switch event behind"
    );
}

/// A delegate or spawned sub-loop inherits the parent's
/// `source_message_event_id`, so before the nested suffix it inherited the
/// parent's `turn_key` too and the per-turn idempotency key swallowed the
/// child's degradation event: a turn in which both parent and child
/// degraded recorded one row and the child's context loss was invisible.
///
/// MUTATION GUARD: drop `into_nested_turn()` from the child below and the
/// two-event assertion goes red.
#[tokio::test]
async fn a_nested_sub_loop_records_its_own_degradation() {
    let temp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(temp.path()).unwrap());
    let policy = crate::security::SecurityPolicy {
        workspace_dir: temp.path().to_path_buf(),
        ..crate::security::SecurityPolicy::default()
    };
    // The one scope a parent turn hands to its delegate / spawn children.
    let scope = ScopeContext {
        policy: &policy,
        sender: "user@example.com",
        channel: "telegram",
        chat_type: "private",
        chat_id: "chat-nested-degrade",
        session_key: None,
        owner_id: None,
        owner_isolated: false,
        topic_id: None,
        task_id: None,
        source_message_event_id: Some("inbound-msg-nested"),
        config_generation_id: None,
        config_source_revision: None,
    };

    let parent = DocumentIngestRuntime::from_scope(Arc::clone(&memory), &scope);
    let child = DocumentIngestRuntime::from_scope(Arc::clone(&memory), &scope).into_nested_turn();
    // Fixture proof: the child really is on the parent's turn lineage, which
    // is what made the two keys collide.
    assert_eq!(
        parent.source_message_event_id, child.source_message_event_id,
        "the child must inherit the parent's message lineage"
    );
    assert_ne!(parent.turn_key, child.turn_key, "the child needs its own turn key");
    assert!(
        child.turn_key.starts_with(&parent.turn_key),
        "the parent's turn must stay readable in the child's key: {}",
        child.turn_key
    );

    let principal = parent.memory_principal();
    async fn degraded_events(memory: &Arc<dyn Memory>, principal: &MemoryPrincipal) -> usize {
        memory
            .list_message_events_recent(principal, 256)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.event_type == CONTEXT_COMPACTION_DEGRADED_EVENT_TYPE)
            .count()
    }

    persist_context_switch_degradation(Some(&parent), "pre_provider_call", "no_provenance", 10, 9, 8).await;
    persist_context_switch_degradation(Some(&child), "pre_provider_call", "no_provenance", 10, 9, 8).await;
    assert_eq!(
        degraded_events(&memory, &principal).await,
        2,
        "parent and child each degraded once, so each must have its own event"
    );

    // Within one runtime the key is still constant: a child that degrades
    // again in the same turn adds nothing.
    for _ in 0..3 {
        persist_context_switch_degradation(Some(&child), "pre_provider_call", "no_provenance", 10, 9, 8).await;
    }
    assert_eq!(
        degraded_events(&memory, &principal).await,
        2,
        "repeated degradation inside one runtime must stay one event"
    );

    // And a second runtime built for the *parent* turn is still deduplicated
    // by the idempotency key, so the suffix did not weaken the parent path.
    let parent_again = DocumentIngestRuntime::from_scope(Arc::clone(&memory), &scope);
    persist_context_switch_degradation(Some(&parent_again), "pre_provider_call", "no_provenance", 10, 9, 8).await;
    assert_eq!(
        degraded_events(&memory, &principal).await,
        2,
        "a second runtime for the same parent turn must not add an event"
    );
}

#[tokio::test]
async fn a_degradation_the_backend_refused_is_retried_instead_of_claimed() {
    // The turn used to claim the write before attempting it, so a backend
    // that was briefly unavailable cost the event for the rest of the turn
    // — silently, because the failure is only a debug line. The claim now
    // follows a landed write; the idempotency key still makes the retry a
    // no-op once one has landed.
    let temp = TempDir::new().unwrap();
    let inner: Arc<dyn Memory> = Arc::new(SqliteMemory::new(temp.path()).unwrap());
    let refusing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let memory: Arc<dyn Memory> = Arc::new(RefusingEventMemory {
        inner: Arc::clone(&inner),
        refusing: Arc::clone(&refusing),
    });
    let envelope = RuntimeEnvelope::agent("workspace-degrade-retry", "run-degrade-retry")
        .with_source_message_event_id("inbound-retry-1");
    let audit = DocumentIngestRuntime::from_envelope(Arc::clone(&memory), &envelope);

    async fn degraded_events(memory: &Arc<dyn Memory>, envelope: &RuntimeEnvelope) -> usize {
        memory
            .list_message_events_recent(&envelope.memory_principal(), 256)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.event_type == CONTEXT_COMPACTION_DEGRADED_EVENT_TYPE)
            .count()
    }

    persist_context_switch_degradation(Some(&audit), "pre_provider_call", "no_provenance", 10, 9, 8).await;
    assert_eq!(
        degraded_events(&inner, &envelope).await,
        0,
        "fixture validity: the refusing backend must really have written nothing"
    );

    // The backend comes back; the same turn must still be able to report.
    refusing.store(false, Ordering::SeqCst);
    persist_context_switch_degradation(Some(&audit), "pre_provider_call", "no_provenance", 10, 9, 8).await;
    assert_eq!(
        degraded_events(&inner, &envelope).await,
        1,
        "a turn whose first write was refused must still record the degradation"
    );

    // And it is claimed exactly once from then on.
    for _ in 0..3 {
        persist_context_switch_degradation(Some(&audit), "pre_provider_call", "no_provenance", 10, 9, 8).await;
    }
    assert_eq!(
        degraded_events(&inner, &envelope).await,
        1,
        "a landed write still claims the turn"
    );
}

/// A cold window that is nothing but one long tool round-trip chain.
///
/// Walking the boundary backwards reaches `start`, which used to mean
/// "nothing to compact": `switch` then answered `Ok(None)` on every
/// rollover and the session silently ran on the lossy trim forever. The
/// boundary must move forward to the first message that can head the hot
/// window instead.
///
/// MUTATION GUARD: delete the forward walk in
/// `compaction_boundary_without_orphan_tool_results` and both halves go red.
#[tokio::test]
async fn a_cold_window_of_only_tool_roundtrips_still_folds_into_one_handoff() {
    let temp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(temp.path()).unwrap());
    let envelope = RuntimeEnvelope::agent("workspace-companion-window", "run-companion-window");
    let audit = DocumentIngestRuntime::from_envelope(Arc::clone(&memory), &envelope);
    let fabric = MemoryFabric::new(Arc::clone(&memory), "workspace-companion-window");
    let provider = ScriptedProvider::from_text_responses(vec!["MODEL_SUMMARY_MUST_NOT_RUN"]);

    // One durable user turn, then 20 uninterrupted tool round-trips, then
    // one durable answer: every message between them is a companion.
    let mut history = vec![
        ChatMessage::system("sys"),
        ChatMessage::user(format!("question {}", "user-context ".repeat(20))),
    ];
    for round in 0..20 {
        history.push(ChatMessage::assistant(build_native_assistant_history(
            "",
            &[ToolCall {
                id: format!("call-{round}"),
                name: "shell".to_string(),
                arguments: "{\"command\":\"ls\"}".to_string(),
            }],
            None,
        )));
        history.push(ChatMessage::tool(
            serde_json::json!({
                "tool_call_id": format!("call-{round}"),
                "content": format!("result {round} {}", "tool-output ".repeat(20)),
            })
            .to_string(),
        ));
    }
    history.push(ChatMessage::assistant(format!(
        "final answer {}",
        "assistant-context ".repeat(20)
    )));
    // The live request: an automatic switch folds only what lies before it
    // (0907335a6), so the round-trip chain is an earlier, answered turn.
    history.push(ChatMessage::user("next question"));
    assert_eq!(history.len(), 44);
    assert_eq!(
        history
            .iter()
            .skip(2)
            .take(40)
            .filter(|message| is_tool_roundtrip_companion(message))
            .count(),
        40,
        "the fixture must be one uninterrupted round-trip chain"
    );

    // The unit the whole outcome turns on.
    assert_eq!(
        compaction_boundary_without_orphan_tool_results(&shape_companions(&history), 1, 41),
        42,
        "a boundary that cannot walk back must walk forward, not give up"
    );

    let persisted = persist_durable_transcript(&fabric, &envelope, &history).await;
    assert_eq!(persisted.len(), 3, "only the three durable turns become events");

    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 1,
        keep_recent_messages: 3,
        max_context_tokens: 50,
        max_context_tokens_explicit: true,
    };
    let before_len = history.len();
    let compacted = apply_configurable_compaction(
        &mut history,
        &provider,
        "model",
        &config,
        Some(&audit),
        "test_companion_window",
    )
    .await
    .expect("a companion-only cold window must not error");

    assert!(compacted, "switch must still make progress on a companion-only window");
    assert!(
        history.len() < before_len / 4,
        "got {} from {before_len}",
        history.len()
    );
    assert_eq!(first_orphan_tool_index(&history), None);
    let handoff = history
        .iter()
        .find(|message| message.content.contains("[context_handoff]"))
        .expect("the window must fold into one handoff");
    assert!(
        handoff.content.contains("\"unpersisted_companion_count\":40"),
        "the handoff must disclose the folded round-trips: {}",
        handoff.content
    );
    assert_eq!(
        history
            .last()
            .map(|message| (message.role.as_str(), message.content.as_str())),
        Some(("user", "next question")),
        "the live request is never folded"
    );
    let events = memory
        .list_message_events_recent(&envelope.memory_principal(), 64)
        .await
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == CONTEXT_COMPACTION_DEGRADED_EVENT_TYPE)
            .count(),
        0,
        "making progress must not be reported as a degradation"
    );
}

/// `record_tool_events = true` is a supported operator setting, and it puts
/// durable `role="tool"` events next to the round-trip messages that
/// provenance folds into their assistant turn. The two must not disagree.
#[tokio::test]
async fn switch_provenance_holds_when_tool_events_are_recorded() {
    let temp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(temp.path()).unwrap());
    let envelope = RuntimeEnvelope::agent("workspace-tool-events", "run-tool-events");
    let audit = DocumentIngestRuntime::from_envelope(Arc::clone(&memory), &envelope);
    let recording = crate::memory::MemoryEventRecording {
        enabled: true,
        record_user_messages: true,
        record_assistant_messages: true,
        record_tool_events: true,
    };
    let fabric = MemoryFabric::new(Arc::clone(&memory), "workspace-tool-events").with_event_recording(recording);
    let provider = ScriptedProvider::from_text_responses(vec!["MODEL_SUMMARY_MUST_NOT_RUN"]);
    let mut history = tool_roundtrip_history_fixture(10);
    let persisted_ids = persist_durable_transcript(&fabric, &envelope, &history).await;
    assert_eq!(persisted_ids.len(), 20);

    // What the operator setting adds on top: one durable event per tool
    // result, interleaved with the durable turns.
    let mut tool_events = 0usize;
    for message in history.iter().filter(|message| message.role == "tool") {
        fabric
            .record_tool_event(envelope.message_scope(), message.content.clone(), None)
            .await
            .unwrap();
        tool_events += 1;
    }
    assert_eq!(tool_events, 10, "the fixture must record real tool events");
    assert_eq!(
        memory
            .list_message_events_recent(&envelope.memory_principal(), 256)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.role == "tool")
            .count(),
        10,
        "fixture is useless unless the tool events are actually durable"
    );

    let cold_window = history.get(1..37).expect("cold window slice").to_vec();
    let companions = shape_companions(&cold_window);
    let provenance = resolve_compaction_event_provenance(
        &*memory,
        envelope.memory_principal(),
        &cold_window,
        RoundCompanions::Marked(&companions),
    )
    .await
    .unwrap()
    .expect("recorded tool events must not make provenance unresolvable");
    assert_eq!(provenance.source_event_ids.len(), 18);
    assert_eq!(provenance.companion_message_count, 18);

    let compacted = apply_configurable_compaction(
        &mut history,
        &provider,
        "model",
        &crate::config::AgentCompactionConfig {
            mode: crate::config::AgentCompactionMode::Switch,
            reserve_tokens: 1,
            keep_recent_messages: 2,
            max_context_tokens: 50,
            max_context_tokens_explicit: true,
        },
        Some(&audit),
        "test_tool_events",
    )
    .await
    .expect("switch must still compact with tool events recorded");
    assert!(compacted);
    assert_eq!(
        memory
            .list_message_events_recent(&envelope.memory_principal(), 256)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.event_type == CONTEXT_COMPACTION_DEGRADED_EVENT_TYPE)
            .count(),
        0,
        "recording tool events must not push switch into permanent degradation"
    );
}

#[tokio::test]
async fn compaction_provenance_refuses_ambiguous_repeated_event_sequences() {
    let tmp = TempDir::new().unwrap();
    let mem: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
    let envelope = RuntimeEnvelope::agent("workspace-a", "ambiguous-compaction");
    let fabric = MemoryFabric::new(mem.clone(), "workspace-a");
    for index in 0..2 {
        fabric
            .record_inbound_user_message(
                envelope.message_scope(),
                "same repeated turn",
                Some(format!("ambiguous-{index}")),
                None,
            )
            .await
            .unwrap();
    }

    let provenance = resolve_compaction_event_provenance(
        mem.as_ref(),
        envelope.memory_principal(),
        &[ChatMessage::user("same repeated turn")],
        RoundCompanions::Acknowledged,
    )
    .await
    .unwrap();
    assert!(
        provenance.is_none(),
        "ambiguous matches must not select arbitrary event IDs"
    );
}

/// The companion flags of a fixture window that carries no recorded
/// provenance (as a caller without a session): read by the round-trip shape.
fn shape_companions(messages: &[ChatMessage]) -> Vec<bool> {
    crate::agent::turn_history::CanonicalHistory::from_test_messages(messages.to_vec()).tool_round_companions()
}

// ---------------------------------------------------------------------------
// Exact switch provenance when store order differs from transcript order
// (REQ-BRANCH-PROVENANCE-LOSSY-TRIM, T1-T5e).
// ---------------------------------------------------------------------------

#[path = "compaction_provenance_patches.rs"]
mod provenance_patches;
