#![cfg(test)]

use super::*;

#[tokio::test]
async fn redux_compaction_keeps_enrichment_only_trim_fallback() {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamOptions, StreamResult,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};

    struct SummaryProvider;

    #[async_trait]
    impl Provider for SummaryProvider {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }

        async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
            Ok(crate::chat::tests::switch_fixture::handoff_summary(
                "ENRICHMENT_ONLY_SUMMARY",
            ))
        }

        async fn chat(&self, _: ChatRequest<'_>, _: &str, _: f64) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse {
                text: Some("unused".into()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            })
        }

        fn supports_streaming(&self) -> bool {
            true
        }

        fn stream_chat_with_history(
            &self,
            _: &[PMsg],
            _: &str,
            _: f64,
            _: StreamOptions,
        ) -> BoxStream<'static, StreamResult<StreamChunk>> {
            stream::iter(vec![Ok(StreamChunk::final_chunk())]).boxed()
        }

        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let original_history = vec![
        PMsg::system("sys"),
        PMsg::user("small old user"),
        PMsg::assistant("small old assistant"),
        PMsg::user("current @huge.txt"),
    ];
    let mut driver_history = original_history.clone();
    let Some(current_user) = driver_history.get_mut(3) else {
        panic!("test fixture must include current user turn");
    };
    current_user.content.push_str(&format!(
        "\n\n[Attached file context from @path mentions]\nRECENT_ENRICHMENT_ONLY {}\n[End attached file context]",
        "hidden ".repeat(1000)
    ));
    let mut compaction_guard_history =
        crate::agent::turn_history::CanonicalHistory::from_test_messages(original_history.clone());
    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 5,
        keep_recent_messages: 1,
        max_context_tokens: 120,
        max_context_tokens_explicit: true,
        ..crate::config::AgentCompactionConfig::default()
    };
    let transcript = crate::chat::tests::switch_fixture::switch_store("enrichment-only", &original_history).await;
    let (action_tx, mut action_rx) = mpsc::channel::<Action>(4);

    let replacement_len = apply_redux_context_rollover(
        &SummaryProvider,
        &mut driver_history,
        &mut compaction_guard_history,
        "model",
        &config,
        Some(&transcript.audit),
        &action_tx,
        crate::chat::action::CompactReason::ContextOverflow,
        "test_enrichment_only_fallback",
    )
    .await
    .unwrap()
    .replacement_len
    .expect("provider-side enrichment pressure should still produce a patch attempt");
    assert_eq!(replacement_len, 1);
    let patch = match action_rx.recv().await.expect("patch action") {
        Action::HistoryCompactionPatchApplied { patch, .. } => patch,
        other => panic!("expected switch patch action, got {other:?}"),
    };
    let reducer_history = original_history
        .get(..original_history.len() - 1)
        .expect("reducer history fixture")
        .to_vec();
    assert!(
        crate::agent::compaction::compaction_patch_guard_matches(&reducer_history, &patch.guard),
        "fallback-preserving patch must still be guarded by reducer persisted source"
    );
    assert!(
        !driver_history
            .iter()
            .any(|message| message.content.contains("RECENT_ENRICHMENT_ONLY")),
        "trim may remove request-local enrichment"
    );
    assert!(
        driver_history
            .iter()
            .any(|message| message.role == "user" && message.content == "current @huge.txt"),
        "the admitted raw request must survive without its request-local enrichment"
    );
}

#[tokio::test]
async fn redux_driver_preserve_trim_floor_preserves_fitting_summary_and_matches_reducer_history() {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamOptions, StreamResult,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    struct OversizedSummaryProvider {
        calls: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl Provider for OversizedSummaryProvider {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
            self.calls.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(crate::chat::tests::switch_fixture::handoff_summary(&format!(
                "SUMMARY_MARKER {}",
                "summary-context ".repeat(12)
            )))
        }
        async fn chat(&self, _: ChatRequest<'_>, _: &str, _: f64) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse {
                text: Some("unused".into()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            })
        }
        fn supports_streaming(&self) -> bool {
            true
        }
        fn stream_chat_with_history(
            &self,
            _: &[PMsg],
            _: &str,
            _: f64,
            _: StreamOptions,
        ) -> BoxStream<'static, StreamResult<StreamChunk>> {
            stream::iter(vec![Ok(StreamChunk::final_chunk())]).boxed()
        }
        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    // Over the window before the switch; the handoff note (in its compact
    // rendering, with the summary) and the request fit after it.
    let original_history = vec![
        PMsg::system("sys"),
        PMsg::user("old user ".repeat(160)),
        PMsg::assistant("old assistant ".repeat(160)),
        PMsg::user("older user ".repeat(160)),
        PMsg::assistant("older assistant ".repeat(160)),
        PMsg::user("recent bulk ".repeat(160)),
    ];
    let mut driver_history = original_history.clone();
    let mut compaction_guard_history =
        crate::agent::turn_history::CanonicalHistory::from_test_messages(original_history.clone());
    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 5,
        keep_recent_messages: 1,
        max_context_tokens: 900,
        max_context_tokens_explicit: true,
        ..crate::config::AgentCompactionConfig::default()
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let provider = OversizedSummaryProvider {
        calls: Arc::clone(&calls),
    };
    let transcript = crate::chat::tests::switch_fixture::switch_store("preserve-fitting", &original_history).await;
    let (action_tx, mut action_rx) = mpsc::channel::<Action>(4);

    let replacement_len = apply_redux_context_rollover(
        &provider,
        &mut driver_history,
        &mut compaction_guard_history,
        "model",
        &config,
        Some(&transcript.audit),
        &action_tx,
        crate::chat::action::CompactReason::ContextOverflow,
        "test_second_trim",
    )
    .await
    .unwrap()
    .replacement_len
    .expect("switch patch must apply");
    // The switch replaces the cold window with its one handoff note; the
    // memory flush message went with the summary modes (58cc67aae).
    assert_eq!(replacement_len, 1, "the handoff note is the one protected replacement");
    assert_eq!(calls.load(AtomicOrdering::SeqCst), 1, "the switch asks for one summary");
    let after_compact = crate::agent::context_budget::plan_context_budget(
        &driver_history,
        &config,
        crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
    );
    assert!(
        !after_compact.over_hard_limit,
        "preserve-trim floor should fully remediate when the protected replacement fits"
    );
    // The guard view keeps the untrimmed compaction the session adopts.
    let durable_source = compaction_guard_history.clone();
    let mut projection_guard = compaction_guard_history.messages().to_vec();
    let _ = trim_redux_driver_context_budget_after_rollover(
        &mut driver_history,
        &mut projection_guard,
        &config,
        Some(replacement_len),
    );

    let patch = match action_rx.recv().await.expect("patch action") {
        Action::HistoryCompactionPatchApplied { patch, .. } => patch,
        other => panic!("expected switch patch action, got {other:?}"),
    };
    let mut reducer_state =
        crate::chat::state::ChatState::new(Arc::from("p"), Arc::from("m"), CancellationToken::new());
    reducer_state.session.history = original_history
        .get(..original_history.len() - 1)
        .expect("reducer history fixture")
        .to_vec();
    let _ = reducer_state.reduce(Action::HistoryCompactionPatchApplied {
        reason: crate::chat::action::CompactReason::ContextOverflow,
        patch,
        compaction_config: config,
    });
    let pending_user = original_history.last().expect("pending user fixture").content.clone();
    let _ = reducer_state.reduce(Action::RecordUserTurn(pending_user, None));

    assert!(
        driver_history
            .iter()
            .any(|message| message.content.contains("SUMMARY_MARKER")),
        "second trim must not delete the provider summary"
    );
    // The trim is the driver's per-request projection only: the reducer
    // saves the untrimmed compaction, in its canonical durable form.
    let canonical = |messages: &[PMsg]| -> Vec<(String, String)> {
        messages
            .iter()
            .enumerate()
            .filter(|(index, message)| {
                (*index == 0 && message.role == "system")
                    || matches!(message.role.as_str(), "user" | "assistant")
                        && !crate::agent::turn_contracts::is_loop_written_user_note(&message.content)
            })
            .map(|(_, message)| (message.role.clone(), message.content.clone()))
            .collect()
    };
    assert_eq!(
        canonical(&reducer_state.session.history),
        canonical(durable_source.messages()),
        "the reducer saves the untrimmed compacted source, never the driver's trim"
    );
}

#[tokio::test]
async fn redux_driver_preserve_trim_floor_drops_unfit_summary_and_matches_reducer_history() {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamOptions, StreamResult,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};

    struct HugeSummaryProvider;
    #[async_trait]
    impl Provider for HugeSummaryProvider {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
            // All six headings first, so the summary keeps its shape when it
            // is cut at its byte bound and is written into the note.
            Ok(format!(
                "{}\n- {}",
                crate::chat::tests::switch_fixture::handoff_summary("SUMMARY_TOO_LARGE"),
                "summary-over-budget ".repeat(800)
            ))
        }
        async fn chat(&self, _: ChatRequest<'_>, _: &str, _: f64) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse {
                text: Some("unused".into()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            })
        }
        fn supports_streaming(&self) -> bool {
            true
        }
        fn stream_chat_with_history(
            &self,
            _: &[PMsg],
            _: &str,
            _: f64,
            _: StreamOptions,
        ) -> BoxStream<'static, StreamResult<StreamChunk>> {
            stream::iter(vec![Ok(StreamChunk::final_chunk())]).boxed()
        }
        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let mut original_history = vec![PMsg::system("sys")];
    for idx in 0..8 {
        original_history.push(PMsg::user(format!(
            "trim-candidate-{idx} {}",
            "recent-bulk ".repeat(80)
        )));
    }
    original_history.push(PMsg::user("current request"));
    let mut driver_history = original_history.clone();
    let mut compaction_guard_history =
        crate::agent::turn_history::CanonicalHistory::from_test_messages(original_history.clone());
    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 10,
        keep_recent_messages: 4,
        max_context_tokens: 90,
        max_context_tokens_explicit: true,
        ..crate::config::AgentCompactionConfig::default()
    };
    let transcript = crate::chat::tests::switch_fixture::switch_store("drops-unfit", &original_history).await;
    let (action_tx, mut action_rx) = mpsc::channel::<Action>(4);

    let replacement_len = apply_redux_context_rollover(
        &HugeSummaryProvider,
        &mut driver_history,
        &mut compaction_guard_history,
        "model",
        &config,
        Some(&transcript.audit),
        &action_tx,
        crate::chat::action::CompactReason::ContextOverflow,
        "test_floor_drops_unfit_summary",
    )
    .await
    .unwrap()
    .replacement_len
    .expect("switch patch must apply");
    assert_eq!(replacement_len, 1);

    let driver_budget = crate::agent::context_budget::plan_context_budget(
        &driver_history,
        &config,
        crate::agent::context_budget::PRE_TURN_FLUSH_THRESHOLD,
    );
    assert!(
        !driver_budget.over_hard_limit,
        "driver history must be under hard limit"
    );
    assert!(
        !driver_history
            .iter()
            .any(|message| message.content.contains("SUMMARY_TOO_LARGE")),
        "floor fallback may drop a summary that cannot fit by itself"
    );

    let patch = match action_rx.recv().await.expect("patch action") {
        Action::HistoryCompactionPatchApplied { patch, .. } => patch,
        other => panic!("expected switch patch action, got {other:?}"),
    };
    assert!(
        patch
            .replacement
            .iter()
            .any(|message| message.content.contains("SUMMARY_TOO_LARGE")),
        "premise: the session's handoff note keeps the summary the provider view dropped"
    );
    let mut reducer_state =
        crate::chat::state::ChatState::new(Arc::from("p"), Arc::from("m"), CancellationToken::new());
    reducer_state.session.history = original_history
        .get(..original_history.len() - 1)
        .expect("reducer history fixture")
        .to_vec();
    let effects = reducer_state.reduce(Action::HistoryCompactionPatchApplied {
        reason: crate::chat::action::CompactReason::ContextOverflow,
        patch,
        compaction_config: config.clone(),
    });
    assert!(
        effects.iter().all(|effect| {
            !matches!(
                effect,
                crate::chat::state::Effect::LogTrace {
                    level: tracing::Level::WARN,
                    msg
                } if msg.contains("guard mismatch")
            )
        }),
        "pending-user timing must not turn an exact rollover into a stale-patch fallback"
    );
    let pending_user = original_history.last().expect("pending user fixture").content.clone();
    let _ = reducer_state.reduce(Action::RecordUserTurn(pending_user.clone(), None));
    assert!(
        reducer_state
            .session
            .history
            .last()
            .is_some_and(|message| message.role == "user" && message.content == pending_user),
        "ordered commit must preserve the durable user turn even when it cannot fit provider context"
    );
}

#[tokio::test]
async fn redux_driver_off_mode_preflight_trims_without_history_compacted_action() {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamOptions, StreamResult,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    struct BudgetCaptureProvider {
        first_tokens: Arc<AtomicUsize>,
        summary_calls: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl Provider for BudgetCaptureProvider {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
            self.summary_calls.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(String::new())
        }
        async fn chat(&self, _: ChatRequest<'_>, _: &str, _: f64) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse {
                text: Some("unused".into()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            })
        }
        fn supports_streaming(&self) -> bool {
            true
        }
        fn stream_chat_with_history(
            &self,
            messages: &[PMsg],
            _: &str,
            _: f64,
            _: StreamOptions,
        ) -> BoxStream<'static, StreamResult<StreamChunk>> {
            self.first_tokens
                .compare_exchange(
                    0,
                    crate::agent::context_budget::measure_history_tokens(messages),
                    AtomicOrdering::SeqCst,
                    AtomicOrdering::SeqCst,
                )
                .ok();
            stream::iter(vec![
                Ok(StreamChunk::delta("off-budget-ok")),
                Ok(StreamChunk::final_chunk()),
            ])
            .boxed()
        }
        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let first_tokens = Arc::new(AtomicUsize::new(0));
    let summary_calls = Arc::new(AtomicUsize::new(0));
    let memory: Arc<dyn Memory> = Arc::new(NoneMemory::new());
    let shutdown = CancellationToken::new();
    let (mut deps, mut action_rx, _hooks, _temp) = build_deps(memory, shutdown);
    deps.provider = Arc::new(BudgetCaptureProvider {
        first_tokens: Arc::clone(&first_tokens),
        summary_calls: Arc::clone(&summary_calls),
    });
    let fixture_deps = deps.clone();
    let fixture_cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, CancellationToken::new())
        .expect("Q42 fixture cleanup owner");
    fixture_cleanup
        .run(async {
            let executor = EffectExecutor::new_with_deps(deps);
            let config = crate::config::AgentCompactionConfig {
                mode: crate::config::AgentCompactionMode::Off,
                reserve_tokens: 10,
                keep_recent_messages: 2,
                max_context_tokens: 120,
                max_context_tokens_explicit: true,
                ..crate::config::AgentCompactionConfig::default()
            };
            let mut history = vec![PMsg::system("sys")];
            for i in 0..24 {
                history.push(PMsg::user(format!("turn {i} {}", "long context ".repeat(40))));
            }
            history.push(PMsg::user("current request"));

            let binding = admit_start_turn_fixture(
                &fixture_deps,
                "draft-budget-off-preflight",
                history
                    .iter()
                    .rev()
                    .find(|message| message.role == "user")
                    .expect("original user input")
                    .content
                    .as_str(),
                false,
            )
            .await
            .expect("Q42 genuine admission prerequisite");
            executor
                .execute(Effect::StartTurn {
                    provider_turn_task_id: None,
                    draft_id: "draft-budget-off-preflight".into(),
                    history,
                    compaction_guard_history: None,
                    compaction_config: Some(config),
                    cancel: CancellationToken::new(),
                    chat_mode: crate::agent::turn_contracts::ChatMode::Edit,
                    turn_spawn_ctx: None,
                    turn_message_send_ctx: None,
                    routing_input: None,
                    turn_binding: Some(binding),
                })
                .await;

            let mut saw_summary_patch = false;
            let mut saw_completion = false;
            for _ in 0..16 {
                let action = tokio::time::timeout(Duration::from_secs(2), action_rx.recv())
                    .await
                    .expect("driver action within 2s")
                    .expect("must arrive");
                match action {
                    Action::HistoryCompactionPatchApplied { .. } => {
                        saw_summary_patch = true;
                    }
                    Action::StreamCompleted { final_text, .. } => {
                        assert!(final_text.contains("off-budget-ok"));
                        saw_completion = true;
                        break;
                    }
                    Action::StreamFailed { err, .. } => {
                        panic!("driver should trim in Off mode before stream request, not fail: {err}");
                    }
                    _ => {}
                }
            }
            assert!(
                saw_completion,
                "driver must complete after Off-mode trim-only preflight"
            );
            assert!(!saw_summary_patch, "Off mode must not dispatch summary patch action");
            assert_eq!(
                summary_calls.load(AtomicOrdering::SeqCst),
                0,
                "Off mode must not call summarizer"
            );
            assert!(
                first_tokens.load(AtomicOrdering::SeqCst) <= 110,
                "Off-mode first provider call must be below literal hard limit 110 tokens"
            );
            Ok::<_, anyhow::Error>(())
        })
        .await
        .expect("Q42 fixture cleanup");
}

#[tokio::test]
async fn redux_driver_summarizer_failure_uses_local_guard_before_stream() {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamOptions, StreamResult,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    struct FailingSummaryProvider {
        first_tokens: Arc<AtomicUsize>,
        summary_calls: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl Provider for FailingSummaryProvider {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
            self.summary_calls.fetch_add(1, AtomicOrdering::SeqCst);
            Err(anyhow::anyhow!("summary unavailable"))
        }
        async fn chat(&self, _: ChatRequest<'_>, _: &str, _: f64) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse {
                text: Some("unused".into()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            })
        }
        fn supports_streaming(&self) -> bool {
            true
        }
        fn stream_chat_with_history(
            &self,
            messages: &[PMsg],
            _: &str,
            _: f64,
            _: StreamOptions,
        ) -> BoxStream<'static, StreamResult<StreamChunk>> {
            self.first_tokens
                .compare_exchange(
                    0,
                    crate::agent::context_budget::measure_history_tokens(messages),
                    AtomicOrdering::SeqCst,
                    AtomicOrdering::SeqCst,
                )
                .ok();
            stream::iter(vec![
                Ok(StreamChunk::delta("trim-fallback-ok")),
                Ok(StreamChunk::final_chunk()),
            ])
            .boxed()
        }
        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let first_tokens = Arc::new(AtomicUsize::new(0));
    let summary_calls = Arc::new(AtomicUsize::new(0));
    // The switch references the turn's stored transcript, so the fixture
    // records it in a real store.
    let memory_dir = TempDir::new().expect("test: memory dir");
    let memory: Arc<dyn Memory> =
        Arc::new(crate::memory::SqliteMemory::new(memory_dir.path()).expect("test: sqlite memory"));
    let shutdown = CancellationToken::new();
    let (mut deps, mut action_rx, _hooks, _temp) = build_deps(Arc::clone(&memory), shutdown);
    deps.provider = Arc::new(FailingSummaryProvider {
        first_tokens: Arc::clone(&first_tokens),
        summary_calls: Arc::clone(&summary_calls),
    });
    let fixture_deps = deps.clone();
    let fixture_cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, CancellationToken::new())
        .expect("Q42 fixture cleanup owner");
    fixture_cleanup
        .run(async {
            let executor = EffectExecutor::new_with_deps(deps);
            let config = crate::config::AgentCompactionConfig {
                mode: crate::config::AgentCompactionMode::Switch,
                reserve_tokens: 10,
                keep_recent_messages: 2,
                max_context_tokens: 120,
                max_context_tokens_explicit: true,
                ..crate::config::AgentCompactionConfig::default()
            };
            let mut history = vec![PMsg::system("sys")];
            for i in 0..24 {
                history.push(PMsg::user(format!("turn {i} {}", "long context ".repeat(40))));
            }

            let binding = admit_start_turn_fixture(
                &fixture_deps,
                "draft-summary-failure",
                history
                    .iter()
                    .rev()
                    .find(|message| message.role == "user")
                    .expect("original user input")
                    .content
                    .as_str(),
                false,
            )
            .await
            .expect("Q42 genuine admission prerequisite");
            crate::chat::tests::switch_fixture::record_transcript(
                &memory,
                binding.envelope(),
                &history,
                "draft-summary-failure",
            )
            .await;
            executor
                .execute(Effect::StartTurn {
                    provider_turn_task_id: None,
                    draft_id: "draft-summary-failure".into(),
                    history,
                    compaction_guard_history: None,
                    compaction_config: Some(config),
                    cancel: CancellationToken::new(),
                    chat_mode: crate::agent::turn_contracts::ChatMode::Edit,
                    turn_spawn_ctx: None,
                    turn_message_send_ctx: None,
                    routing_input: None,
                    turn_binding: Some(binding),
                })
                .await;

            let mut saw_handoff_without_summary = false;
            let mut saw_completion = false;
            for _ in 0..16 {
                let action = tokio::time::timeout(Duration::from_secs(2), action_rx.recv())
                    .await
                    .expect("driver action within 2s")
                    .expect("must arrive");
                match action {
                    Action::HistoryCompactionPatchApplied { patch, .. } => {
                        // The local guard summary went with the summary modes
                        // (58cc67aae): a failed summary leaves the switch's
                        // handoff note without one. The reducer patch carries
                        // the whole compacted reducer history; it holds exactly
                        // one handoff note.
                        let notes: Vec<_> = patch
                            .replacement
                            .iter()
                            .filter_map(|message| crate::agent::compaction::validated_context_handoff(&message.content))
                            .collect();
                        saw_handoff_without_summary |=
                            matches!(notes.as_slice(), [handoff] if handoff.summary().is_none());
                    }
                    Action::StreamCompleted { final_text, .. } => {
                        assert!(final_text.contains("trim-fallback-ok"));
                        saw_completion = true;
                        break;
                    }
                    Action::StreamFailed { err, .. } => {
                        panic!("driver should fail soft to trim: {err}")
                    }
                    _ => {}
                }
            }

            assert!(saw_completion, "driver must complete after summary failure trim");
            assert!(
                saw_handoff_without_summary,
                "summary failure must still dispatch the switch's handoff note, without a summary"
            );
            assert_eq!(
                summary_calls.load(AtomicOrdering::SeqCst),
                1,
                "the turn's one automatic switch asks for one summary"
            );
            assert!(
                first_tokens.load(AtomicOrdering::SeqCst) <= 110,
                "summary failure fallback must stream under literal hard limit 110"
            );
            Ok::<_, anyhow::Error>(())
        })
        .await
        .expect("Q42 fixture cleanup");
}

#[tokio::test]
async fn redux_driver_overflow_retry_uses_provider_summary_patch() {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamError, StreamOptions,
        StreamResult,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};
    use parking_lot::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    struct OverflowThenSuccessProvider {
        stream_calls: Arc<AtomicUsize>,
        summary_calls: Arc<AtomicUsize>,
        retry_history: Arc<Mutex<Option<Vec<PMsg>>>>,
    }
    #[async_trait]
    impl Provider for OverflowThenSuccessProvider {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
            self.summary_calls.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(crate::chat::tests::switch_fixture::handoff_summary(
                "OVERFLOW_PROVIDER_SUMMARY",
            ))
        }
        async fn chat(&self, _: ChatRequest<'_>, _: &str, _: f64) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse {
                text: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
            })
        }
        fn supports_streaming(&self) -> bool {
            true
        }
        fn stream_chat_with_history(
            &self,
            messages: &[PMsg],
            _: &str,
            _: f64,
            _: StreamOptions,
        ) -> BoxStream<'static, StreamResult<StreamChunk>> {
            let call = self.stream_calls.fetch_add(1, AtomicOrdering::SeqCst);
            if call == 0 {
                stream::iter(vec![Err::<StreamChunk, _>(StreamError::Provider(
                    "context_length_exceeded".into(),
                ))])
                .boxed()
            } else {
                let mut guard = self.retry_history.lock();
                if guard.is_none() {
                    *guard = Some(messages.to_vec());
                }
                stream::iter(vec![
                    Ok(StreamChunk::delta("summary-retry-ok")),
                    Ok(StreamChunk::final_chunk()),
                ])
                .boxed()
            }
        }
        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let stream_calls = Arc::new(AtomicUsize::new(0));
    let summary_calls = Arc::new(AtomicUsize::new(0));
    let retry_history = Arc::new(Mutex::new(None));
    // The switch references the turn's stored transcript, so the fixture
    // records it in a real store.
    let memory_dir = TempDir::new().expect("test: memory dir");
    let memory: Arc<dyn Memory> =
        Arc::new(crate::memory::SqliteMemory::new(memory_dir.path()).expect("test: sqlite memory"));
    let shutdown = CancellationToken::new();
    let (mut deps, mut action_rx, _hooks, _temp) = build_deps(Arc::clone(&memory), shutdown);
    deps.provider = Arc::new(OverflowThenSuccessProvider {
        stream_calls: Arc::clone(&stream_calls),
        summary_calls: Arc::clone(&summary_calls),
        retry_history: Arc::clone(&retry_history),
    });
    let fixture_deps = deps.clone();
    let fixture_cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, CancellationToken::new())
        .expect("Q42 fixture cleanup owner");
    fixture_cleanup
        .run(async {
            let executor = EffectExecutor::new_with_deps(deps);
            let config = crate::config::AgentCompactionConfig {
                mode: crate::config::AgentCompactionMode::Switch,
                reserve_tokens: 10,
                keep_recent_messages: 2,
                max_context_tokens: 2_500,
                max_context_tokens_explicit: true,
                ..crate::config::AgentCompactionConfig::default()
            };
            let mut history = vec![PMsg::system("sys")];
            for i in 0..12 {
                history.push(PMsg::user(format!("turn {i} {}", "overflow context ".repeat(18))));
            }

            let binding = admit_start_turn_fixture(
                &fixture_deps,
                "draft-overflow-summary",
                history
                    .iter()
                    .rev()
                    .find(|message| message.role == "user")
                    .expect("original user input")
                    .content
                    .as_str(),
                false,
            )
            .await
            .expect("Q42 genuine admission prerequisite");
            crate::chat::tests::switch_fixture::record_transcript(
                &memory,
                binding.envelope(),
                &history,
                "draft-overflow-summary",
            )
            .await;
            executor
                .execute(Effect::StartTurn {
                    provider_turn_task_id: None,
                    draft_id: "draft-overflow-summary".into(),
                    history,
                    compaction_guard_history: None,
                    compaction_config: Some(config),
                    cancel: CancellationToken::new(),
                    chat_mode: crate::agent::turn_contracts::ChatMode::Edit,
                    turn_spawn_ctx: None,
                    turn_message_send_ctx: None,
                    routing_input: None,
                    turn_binding: Some(binding),
                })
                .await;

            let mut saw_summary_patch = false;
            let mut saw_feedback = false;
            let mut saw_context_update = false;
            for _ in 0..16 {
                let action = tokio::time::timeout(Duration::from_secs(2), action_rx.recv())
                    .await
                    .expect("driver action within 2s")
                    .expect("must arrive");
                match action {
                    Action::HistoryCompactionPatchApplied { patch, .. } => {
                        saw_summary_patch = true;
                        assert!(
                            patch
                                .replacement
                                .iter()
                                .any(|message| message.content.contains("OVERFLOW_PROVIDER_SUMMARY")),
                            "overflow retry patch must carry provider summary"
                        );
                    }
                    Action::ContextWindowUpdated {
                        used_context_tokens: Some(used),
                        max_context_tokens: Some(max),
                    } => {
                        saw_context_update = true;
                        assert_eq!(max, 2_500);
                        assert!(
                            used <= 2_490,
                            "overflow context window update should use compacted history: {used}"
                        );
                    }
                    Action::SystemMessageAdded { text } => {
                        saw_feedback = true;
                        assert!(
                            text.contains("Compacted context") || text.contains("Context already compact"),
                            "overflow feedback should describe compaction result: {text}"
                        );
                    }
                    Action::StreamCompleted { final_text, .. } => {
                        assert!(final_text.contains("summary-retry-ok"));
                        break;
                    }
                    Action::StreamFailed { err, .. } => {
                        panic!("driver should recover after summary retry: {err}")
                    }
                    _ => {}
                }
            }

            assert!(saw_summary_patch, "overflow retry must dispatch exact summary patch");
            assert!(
                saw_feedback,
                "overflow retry must dispatch user-visible compact feedback"
            );
            assert!(
                saw_context_update,
                "overflow retry must update context-window UI metadata after mid-turn compaction"
            );
            assert_eq!(summary_calls.load(AtomicOrdering::SeqCst), 1);
            assert_eq!(
                stream_calls.load(AtomicOrdering::SeqCst),
                2,
                "this fixture should recover on its first progress-making retry"
            );
            let retry = retry_history.lock().clone().expect("retry history");
            assert!(
                retry
                    .iter()
                    .any(|message| message.content.contains("OVERFLOW_PROVIDER_SUMMARY")),
                "retry provider request must include summary"
            );
            Ok::<_, anyhow::Error>(())
        })
        .await
        .expect("Q42 fixture cleanup");
}

/// **S3 T3-1 Step 3**: more than one context overflow retry → StreamFailed.
#[tokio::test]
async fn t31_driver_context_overflow_exhausted_emits_stream_failed() {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamError, StreamOptions,
        StreamResult,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};

    struct AlwaysOverflowProvider;
    #[async_trait]
    impl Provider for AlwaysOverflowProvider {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }
        async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
            Ok(String::new())
        }
        async fn chat(&self, _: ChatRequest<'_>, _: &str, _: f64) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse {
                text: None,
                tool_calls: Vec::new(),
                reasoning_content: None,
            })
        }
        fn supports_streaming(&self) -> bool {
            true
        }
        fn stream_chat_with_history(
            &self,
            _: &[PMsg],
            _: &str,
            _: f64,
            _: StreamOptions,
        ) -> BoxStream<'static, StreamResult<StreamChunk>> {
            stream::iter(vec![Err::<StreamChunk, _>(StreamError::Provider(
                "context_length_exceeded: please reduce input".into(),
            ))])
            .boxed()
        }
        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let memory: Arc<dyn Memory> = Arc::new(NoneMemory::new());
    let shutdown = CancellationToken::new();
    let (mut deps, mut action_rx, _hooks, _temp) = build_deps(memory, shutdown);
    deps.provider = Arc::new(AlwaysOverflowProvider);
    let fixture_deps = deps.clone();
    let fixture_cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, CancellationToken::new())
        .expect("Q42 fixture cleanup owner");
    fixture_cleanup
        .run(async {
            let executor = EffectExecutor::new_with_deps(deps);
            let binding = admit_start_turn_fixture(&fixture_deps, "draft-overflow-fail", &"x".repeat(1000), false)
                .await
                .expect("Q42 genuine admission prerequisite");
            executor
                .execute(Effect::StartTurn {
                    provider_turn_task_id: None,
                    draft_id: "draft-overflow-fail".into(),
                    history: vec![crate::providers::traits::ChatMessage {
                        role: "user".into(),
                        content: "x".repeat(1000),
                    }],
                    compaction_guard_history: None,
                    compaction_config: None,
                    cancel: CancellationToken::new(),
                    chat_mode: crate::agent::turn_contracts::ChatMode::Edit,
                    turn_spawn_ctx: None,
                    turn_message_send_ctx: None,
                    routing_input: None,
                    turn_binding: Some(binding),
                })
                .await;

            let mut saw_failed = false;
            for _ in 0..16 {
                let action = tokio::time::timeout(Duration::from_secs(2), action_rx.recv())
                    .await
                    .expect("action within 2s")
                    .expect("must arrive");
                if let Action::StreamFailed { err, .. } = &action {
                    assert!(
                        err.contains("context overflow") || err.contains("context_length_exceeded"),
                        "err must mention overflow: {err}"
                    );
                    saw_failed = true;
                    break;
                }
            }
            assert!(saw_failed, "must emit StreamFailed after overflow retries exhausted");
            Ok::<_, anyhow::Error>(())
        })
        .await
        .expect("Q42 fixture cleanup");
}

#[tokio::test]
async fn tui_preflight_irreducible_request_fails_before_provider() {
    use crate::providers::traits::{ChatMessage, StreamChunk, StreamOptions, StreamResult};
    use futures::stream::{self, BoxStream, StreamExt};

    struct UnreachedProvider(Arc<AtomicUsize>);
    #[async_trait::async_trait]
    impl Provider for UnreachedProvider {
        async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            anyhow::bail!("irreducible TUI input must fail before compaction or dispatch")
        }
        fn supports_streaming(&self) -> bool {
            true
        }
        fn stream_chat_with_history(
            &self,
            _: &[ChatMessage],
            _: &str,
            _: f64,
            _: StreamOptions,
        ) -> BoxStream<'static, StreamResult<StreamChunk>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            stream::iter(vec![Ok(StreamChunk::final_chunk())]).boxed()
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let (mut deps, mut actions, _hooks, _tmp) = build_deps(Arc::new(NoneMemory::new()), CancellationToken::new());
    deps.provider = Arc::new(UnreachedProvider(Arc::clone(&calls)));
    let fixture_deps = deps.clone();
    let request = "irreducible current request ".repeat(20).trim_end().to_owned();
    let cleanup =
        crate::runtime::turn_cleanup::CleanupScope::new(None, CancellationToken::new()).expect("TUI preflight cleanup");
    cleanup
        .run(async {
            let binding = admit_start_turn_fixture(&fixture_deps, "draft-capacity", &request, false)
                .await
                .expect("real TUI admission");
            let history = vec![
                ChatMessage::system("sys"),
                ChatMessage::user("old request"),
                ChatMessage::assistant("old context ".repeat(500)),
                ChatMessage::user(&request),
            ];
            let config = crate::config::AgentCompactionConfig {
                mode: crate::config::AgentCompactionMode::Switch,
                max_context_tokens: 32,
                max_context_tokens_explicit: true,
                reserve_tokens: 10,
                keep_recent_messages: 1,
                ..crate::config::AgentCompactionConfig::default()
            };
            EffectExecutor::new_with_deps(deps)
                .execute(Effect::StartTurn {
                    provider_turn_task_id: None,
                    draft_id: "draft-capacity".into(),
                    history,
                    compaction_guard_history: None,
                    compaction_config: Some(config),
                    cancel: CancellationToken::new(),
                    chat_mode: crate::agent::turn_contracts::ChatMode::Edit,
                    turn_spawn_ctx: None,
                    turn_message_send_ctx: None,
                    routing_input: None,
                    turn_binding: Some(binding),
                })
                .await;
            loop {
                match tokio::time::timeout(Duration::from_secs(5), actions.recv())
                    .await
                    .expect("TUI capacity action")
                    .expect("action channel")
                {
                    Action::StreamFailed { err, retryable, .. } => {
                        assert!(err.starts_with("Context capacity exceeded:"), "{err}");
                        assert!(!retryable);
                        break;
                    }
                    Action::HistoryCompactionPatchApplied { .. } | Action::StreamCompleted { .. } => {
                        panic!("irreducible input cannot be mutated or answered")
                    }
                    _ => {}
                }
            }
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
            Ok::<_, anyhow::Error>(())
        })
        .await
        .expect("TUI cleanup completes");
}

#[test]
fn tui_preflight_trim_preserves_current_request() {
    use crate::providers::ChatMessage;
    for replacement_len in [None, Some(1)] {
        let request = "live request ".repeat(500);
        let mut history = vec![
            ChatMessage::system("sys"),
            ChatMessage::assistant("old summary"),
            ChatMessage::user(&request),
        ];
        let mut guard = history.clone();
        let config = crate::config::AgentCompactionConfig {
            max_context_tokens: 128,
            reserve_tokens: 10,
            ..crate::config::AgentCompactionConfig::default()
        };
        trim_redux_driver_context_budget_after_rollover(&mut history, &mut guard, &config, replacement_len);
        assert_eq!(
            history
                .iter()
                .filter(|m| m.role == "user" && m.content == request)
                .count(),
            1
        );
        assert_eq!(
            history.iter().map(|m| (&m.role, &m.content)).collect::<Vec<_>>(),
            guard.iter().map(|m| (&m.role, &m.content)).collect::<Vec<_>>()
        );
        let error = crate::agent::context_preflight::ensure_current_request_capacity(&history, &config)
            .expect_err("oversized request remains intact and typed");
        assert!(matches!(
            error.downcast_ref::<crate::agent::turn_contracts::ContextCapacityError>(),
            Some(crate::agent::turn_contracts::ContextCapacityError::RequestTooLarge { .. })
        ));
    }
}

/// Whole-test bound: everything awaited here is in-process.
const ROLLOVER_TEST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// Regression for the `/compact` → switch panic: the guard describes the
/// 50-message source while the provider view holds only 17 messages. The
/// rollover must compact the source and rebuild the provider view from it with
/// the enriched request as its final message, exactly once.
#[tokio::test]
async fn redux_rollover_compacts_the_source_and_rebuilds_a_shorter_provider_view() {
    tokio::time::timeout(ROLLOVER_TEST_DEADLINE, async {
        use crate::providers::traits::{
            ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamOptions,
            StreamResult,
        };
        use async_trait::async_trait;
        use futures::stream::{self, BoxStream, StreamExt};

        const SOURCE_LEN: usize = 50;
        const PROVIDER_VIEW_LEN: usize = 17;
        const REQUEST: &str = "current request about the planted fact";
        const ENRICHMENT: &str =
            "\n\n[Attached file context from @path mentions]\nENRICHED_ONLY\n[End attached file context]";

        struct SummaryProvider;

        #[async_trait]
        impl Provider for SummaryProvider {
            fn capabilities(&self) -> ProviderCapabilities {
                ProviderCapabilities::default()
            }

            async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
                Ok(crate::chat::tests::switch_fixture::handoff_summary("ROLLOVER_SUMMARY"))
            }

            async fn chat(&self, _: ChatRequest<'_>, _: &str, _: f64) -> anyhow::Result<ChatResponse> {
                Ok(ChatResponse {
                    text: Some("unused".into()),
                    tool_calls: Vec::new(),
                    reasoning_content: None,
                })
            }

            fn supports_streaming(&self) -> bool {
                true
            }

            fn stream_chat_with_history(
                &self,
                _: &[PMsg],
                _: &str,
                _: f64,
                _: StreamOptions,
            ) -> BoxStream<'static, StreamResult<StreamChunk>> {
                stream::iter(vec![Ok(StreamChunk::final_chunk())]).boxed()
            }

            async fn warmup(&self) -> anyhow::Result<()> {
                Ok(())
            }
        }

        let mut source = vec![PMsg::system("sys")];
        for index in 1..SOURCE_LEN - 1 {
            let filler = "filler ".repeat(20);
            source.push(if index % 2 == 1 {
                PMsg::user(format!("old question {index} {filler}"))
            } else {
                PMsg::assistant(format!("old answer {index} {filler}"))
            });
        }
        source.push(PMsg::user(REQUEST));
        assert_eq!(source.len(), SOURCE_LEN, "test fixture: source length");
        let mut provider_view = vec![PMsg::system("sys")];
        provider_view.extend(
            source
                .iter()
                .skip(SOURCE_LEN - (PROVIDER_VIEW_LEN - 1))
                .take(PROVIDER_VIEW_LEN - 2)
                .cloned(),
        );
        provider_view.push(PMsg::user(format!("{REQUEST}{ENRICHMENT}")));
        assert_eq!(
            provider_view.len(),
            PROVIDER_VIEW_LEN,
            "test fixture: provider view length"
        );
        let mut guard_history = crate::agent::turn_history::CanonicalHistory::from_test_messages(source.clone());
        let config = crate::config::AgentCompactionConfig {
            mode: crate::config::AgentCompactionMode::Switch,
            reserve_tokens: 10,
            keep_recent_messages: 4,
            max_context_tokens: 400,
            max_context_tokens_explicit: true,
            ..crate::config::AgentCompactionConfig::default()
        };
        let transcript = crate::chat::tests::switch_fixture::switch_store("rollover-shorter-view", &source).await;
        let (action_tx, mut action_rx) = mpsc::channel::<Action>(4);

        let outcome = apply_redux_context_rollover(
            &SummaryProvider,
            &mut provider_view,
            &mut guard_history,
            "model",
            &config,
            Some(&transcript.audit),
            &action_tx,
            crate::chat::action::CompactReason::ContextOverflow,
            "test_rollover_shorter_provider_view",
        )
        .await
        .expect("test: a valid source patch must not abort the rollover");

        assert!(
            outcome.replacement_len.is_some(),
            "a patch whose guard describes the source must apply: {outcome:?}"
        );
        assert!(
            guard_history.len() < SOURCE_LEN
                && guard_history
                    .messages()
                    .iter()
                    .any(|m| m.content.contains("ROLLOVER_SUMMARY")),
            "the source must be compacted"
        );
        let last = provider_view.last().expect("test: provider view is not empty");
        assert!(
            last.role == "user" && last.content.contains("ENRICHED_ONLY"),
            "the provider view's final message must be the enriched request"
        );
        let request_count = provider_view
            .iter()
            .filter(|message| message.content.starts_with(REQUEST))
            .count();
        assert_eq!(
            request_count, 1,
            "the request must occur exactly once in the provider view"
        );
        match action_rx.try_recv() {
            Ok(Action::HistoryCompactionPatchApplied { .. }) => {}
            other => panic!("expected the reducer patch after a successful rollover, got {other:?}"),
        }
    })
    .await
    .expect("the test finishes within ROLLOVER_TEST_DEADLINE");
}
