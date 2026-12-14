#![cfg(test)]

use super::*;

/// **S3 T3-1 Step 4**: basic ApprovalRouter resolve / register path.
#[tokio::test]
async fn t31_approval_router_register_and_resolve_basic() {
    let router = ApprovalRouter::new();
    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    router.register("call-1".to_string(), tx);
    assert!(router.resolve("call-1", true), "resolve should find the tx");
    assert!(rx.await.expect("oneshot rx must resolve"));
    // resolving the same id a second time must return false (nothing pending)
    assert!(!router.resolve("call-1", false), "second resolve must miss");
}

#[tokio::test]
async fn supervised_chat_denial_never_executes_the_recorded_call() {
    interactive_exact_call(false).await;
}

#[tokio::test]
async fn supervised_chat_approval_executes_the_recorded_call_exactly_once() {
    interactive_exact_call(true).await;
}

async fn interactive_exact_call(approved: bool) {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamOptions, StreamResult,
        ToolCallChunk,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};
    use sha2::{Digest as _, Sha256};
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    struct PendingShell {
        executed: Arc<AtomicUsize>,
        arguments: Arc<parking_lot::Mutex<Vec<serde_json::Value>>>,
    }

    #[async_trait]
    impl crate::tools::Tool for PendingShell {
        fn name(&self) -> &str {
            "shell"
        }

        fn description(&self) -> &str {
            "shell"
        }

        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type":"object", "properties":{"command":{"type":"string"}},
                "required":["command"], "additionalProperties":false})
        }

        async fn execute(&self, args: serde_json::Value) -> anyhow::Result<crate::tools::ToolResult> {
            self.executed.fetch_add(1, AtomicOrdering::SeqCst);
            self.arguments.lock().push(args);
            Ok(crate::tools::ToolResult {
                success: true,
                output: "exact call executed".into(),
                error: None,
            })
        }
    }

    struct ToolThenText {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Provider for ToolThenText {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::default()
        }

        async fn chat_with_system(&self, _: Option<&str>, _: &str, _: &str, _: f64) -> anyhow::Result<String> {
            Ok(String::new())
        }

        async fn chat(&self, _: ChatRequest<'_>, _: &str, _: f64) -> anyhow::Result<ChatResponse> {
            anyhow::bail!("test: only streamed main requests are expected")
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
            if self.calls.fetch_add(1, AtomicOrdering::SeqCst) == 0 {
                stream::iter(vec![
                    Ok(StreamChunk::tool_call_chunk(vec![ToolCallChunk::new(
                        "call-pending-shell",
                        "shell",
                        r#"{"command":"echo pending"}"#,
                        0,
                    )])),
                    Ok(StreamChunk::final_chunk()),
                ])
                .boxed()
            } else {
                stream::iter(vec![
                    Ok(StreamChunk::delta("interactive approval complete")),
                    Ok(StreamChunk::final_chunk()),
                ])
                .boxed()
            }
        }

        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let executed = Arc::new(AtomicUsize::new(0));
    let arguments = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let memory: Arc<dyn Memory> = Arc::new(NoneMemory::new());
    let shutdown = CancellationToken::new();
    let (mut deps, mut action_rx, _hooks, _temp) = build_deps(memory, shutdown);
    deps.provider = Arc::new(ToolThenText {
        calls: Arc::new(AtomicUsize::new(0)),
    });
    deps.tools_registry = Some(Arc::new(vec![Box::new(PendingShell {
        executed: Arc::clone(&executed),
        arguments: Arc::clone(&arguments),
    }) as Box<dyn crate::tools::Tool>]));
    deps.tool_security_policy = tool_security_policy(crate::security::AutonomyLevel::Supervised);
    let (binding, cleanup) =
        admit_owned_start_turn_fixture(&deps, "draft-pending-approval", "stream the fixture reply", true)
            .await
            .expect("Q42 genuine admission prerequisite");
    let router = Arc::clone(&deps.approval_router);
    let executor = EffectExecutor::new_with_deps(deps);
    executor
        .execute(Effect::StartTurn {
            provider_turn_task_id: None,
            draft_id: "draft-pending-approval".into(),
            history: Vec::new(),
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

    let mut reviewed = None;
    let mut saw_completion = false;
    for _ in 0..32 {
        let action = tokio::time::timeout(Duration::from_secs(3), action_rx.recv())
            .await
            .expect("test: interactive action within bound")
            .expect("test: action channel remains open");
        match action {
            Action::ToolApprovalRequested {
                name, tool_id, args, ..
            } => {
                assert_eq!(name, "shell");
                assert_eq!(executed.load(AtomicOrdering::SeqCst), 0, "review precedes execution");
                let recorded: serde_json::Value = serde_json::from_str(&args).expect("test: reviewed arguments");
                assert_eq!(recorded, serde_json::json!({"command":"echo pending"}));
                reviewed = Some(Sha256::digest(recorded.to_string().as_bytes()));
                assert!(
                    router.resolve(&tool_id, approved),
                    "resolve the actual execution-owned request"
                );
                assert!(
                    !router.resolve(&tool_id, true),
                    "a repeated approval cannot execute again"
                );
            }
            Action::ToolStarted { .. } => assert!(approved && reviewed.is_some()),
            Action::ToolFinished { success, name, .. } => {
                assert_eq!(name, "shell");
                assert_eq!(success, approved);
            }
            Action::StreamCompleted { .. } => {
                saw_completion = true;
                break;
            }
            Action::StreamFailed { err, .. } => panic!("test: interactive turn failed: {err}"),
            _ => {}
        }
    }
    assert!(saw_completion, "interactive turn completes");
    let reviewed = reviewed.expect("test: actual call was reviewed");
    assert_eq!(executed.load(AtomicOrdering::SeqCst), usize::from(approved));
    {
        let calls = arguments.lock();
        assert_eq!(calls.len(), usize::from(approved));
        if approved {
            let actual = calls.first().expect("test: one backend call");
            let business = serde_json::json!({"command": actual.get("command").expect("test: executed command")});
            assert_eq!(
                Sha256::digest(business.to_string().as_bytes()),
                reviewed,
                "backend executes the exact reviewed argument digest"
            );
        }
    }
    let expected_row = if approved {
        "operation_id=call-pending-shell capability=shell verdict=approved"
    } else {
        "operation_id=call-pending-shell capability=shell verdict=denied cause=user_rejected"
    };
    assert_eq!(
        approval_row_count(expected_row),
        1,
        "the approval resolution is recorded once in the chat tool ledger"
    );
    finish_owned_start_turn_fixture(cleanup).await;
}

/// How many `tool.approval.resolved` rows with exactly `content` the chat
/// tests' dedicated tool ledger holds (the service's ledger under
/// `NoneMemory`). A single-row count query, so the read is bounded.
fn approval_row_count(content: &str) -> i64 {
    let database = rusqlite::Connection::open_with_flags(
        chat_test_workspace().join("memory/tool-ledger.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("test: open the chat tool ledger");
    database
        .query_row(
            "SELECT COUNT(*) FROM message_events WHERE event_type = 'tool.approval.resolved' AND content = ?1",
            [content],
            |row| row.get(0),
        )
        .expect("test: count approval rows")
}

/// **S3 T3-1 Step 5**: io error retry — the driver succeeds on attempt 3 after io errors on attempts 1 and 2.
///
/// A short backoff keeps the unit test fast (1s+2s, 3.5s in total, comfortably inside the unit
/// test timeout).
#[tokio::test]
async fn t31_driver_network_timeout_retries_with_backoff_then_succeeds() {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamError, StreamOptions,
        StreamResult,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    struct FlakyProvider {
        counter: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl Provider for FlakyProvider {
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
            let n = self.counter.fetch_add(1, AtomicOrdering::SeqCst);
            if n < 2 {
                stream::iter(vec![Err::<StreamChunk, _>(StreamError::Io(std::io::Error::other(
                    "simulated network timeout",
                )))])
                .boxed()
            } else {
                stream::iter(vec![
                    Ok(StreamChunk::delta("recovered")),
                    Ok(StreamChunk::final_chunk()),
                ])
                .boxed()
            }
        }
        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let memory: Arc<dyn Memory> = Arc::new(NoneMemory::new());
    let shutdown = CancellationToken::new();
    let (mut deps, mut action_rx, _hooks, _temp) = build_deps(memory, shutdown);
    deps.provider = Arc::new(FlakyProvider {
        counter: Arc::new(AtomicUsize::new(0)),
    });
    let fixture_deps = deps.clone();
    let fixture_cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, CancellationToken::new())
        .expect("Q42 fixture cleanup owner");
    fixture_cleanup
        .run(async {
            let executor = EffectExecutor::new_with_deps(deps);
            let binding = admit_start_turn_fixture(&fixture_deps, "draft-flaky", "stream the fixture reply", false)
                .await
                .expect("Q42 genuine admission prerequisite");
            executor
                .execute(Effect::StartTurn {
                    provider_turn_task_id: None,
                    draft_id: "draft-flaky".into(),
                    history: Vec::new(),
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

            let mut retry_attempts: u32 = 0;
            let mut saw_completion = false;
            // total time budget: ~3.5s of real sleep + some RTT, with 8s of headroom.
            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            loop {
                assert!(std::time::Instant::now() < deadline, "test deadline exceeded");
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let action = match tokio::time::timeout(remaining.min(Duration::from_secs(4)), action_rx.recv()).await {
                    Ok(Some(a)) => a,
                    Ok(None) => break,
                    Err(_) => continue,
                };
                match action {
                    Action::StreamRetryAttempt { attempt, .. } => {
                        retry_attempts = retry_attempts.max(attempt);
                    }
                    Action::StreamCompleted { final_text, .. } => {
                        assert!(final_text.contains("recovered"));
                        saw_completion = true;
                        break;
                    }
                    Action::StreamFailed { err, .. } => {
                        panic!("driver should retry, not fail: {err}");
                    }
                    _ => {}
                }
            }
            assert!(
                retry_attempts >= 1,
                "must emit at least one StreamRetryAttempt (got {retry_attempts})"
            );
            assert!(saw_completion, "must complete after backoff retries");
            Ok::<_, anyhow::Error>(())
        })
        .await
        .expect("Q42 fixture cleanup");
}

/// A transient network error after reasoning-only output (before any visible
/// text has been relayed or any tool has executed) is safe to retry: the
/// interrupted reasoning buffer is truncated back to the round boundary so the
/// retried attempt produces a clean reply with zero duplicated reasoning.
#[tokio::test]
async fn driver_retries_transient_network_error_after_reasoning_without_duplication() {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamError, StreamOptions,
        StreamResult,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    struct PartialReasoningThenRecoverProvider {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Provider for PartialReasoningThenRecoverProvider {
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
            let attempt = self.calls.fetch_add(1, AtomicOrdering::SeqCst);
            if attempt == 0 {
                stream::iter(vec![
                    Ok(StreamChunk::reasoning_delta("partial reasoning")),
                    Err(StreamError::Io(std::io::Error::other("stream interrupted"))),
                ])
                .boxed()
            } else {
                stream::iter(vec![
                    Ok(StreamChunk::reasoning_delta("clean reasoning")),
                    Ok(StreamChunk::delta("clean answer")),
                    Ok(StreamChunk::final_chunk()),
                ])
                .boxed()
            }
        }

        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let memory: Arc<dyn Memory> = Arc::new(NoneMemory::new());
    let shutdown = CancellationToken::new();
    let (mut deps, mut action_rx, _hooks, _temp) = build_deps(memory, shutdown);
    deps.provider = Arc::new(PartialReasoningThenRecoverProvider {
        calls: Arc::clone(&calls),
    });
    let (binding, fixture_cleanup) = admit_owned_start_turn_fixture(
        &deps,
        "draft-partial-reasoning-retry",
        "stream the fixture reply",
        false,
    )
    .await
    .expect("Q42 genuine admission prerequisite");
    let executor = EffectExecutor::new_with_deps(deps);
    executor
        .execute(Effect::StartTurn {
            provider_turn_task_id: None,
            draft_id: "draft-partial-reasoning-retry".into(),
            history: Vec::new(),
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

    let mut retry_attempts = 0_u32;
    let completed = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match action_rx.recv().await {
                Some(Action::StreamRetryAttempt { attempt, .. }) => retry_attempts = retry_attempts.max(attempt),
                Some(Action::StreamCompleted {
                    final_text, reasoning, ..
                }) => break (final_text, reasoning),
                Some(Action::StreamFailed { err, .. }) => panic!("expected clean retry recovery, got failure: {err}"),
                Some(_) => {}
                None => panic!("action channel closed before StreamCompleted"),
            }
        }
    })
    .await
    .expect("guarded reasoning retry must complete promptly");

    assert_eq!(
        calls.load(AtomicOrdering::SeqCst),
        2,
        "interrupted reasoning-only stream must retry once and recover"
    );
    assert_eq!(retry_attempts, 1, "must record one retry attempt");
    assert_eq!(completed.0, "clean answer");
    assert_eq!(
        completed.1, "clean reasoning",
        "partial reasoning from the interrupted attempt must be discarded before retry"
    );
    finish_owned_start_turn_fixture(fixture_cleanup).await;
}

/// An unguarded stream that has already relayed visible text to the caller
/// must not be replayed after a mid-stream network error, because replaying
/// would duplicate already-displayed assistant text.
#[tokio::test]
async fn driver_does_not_retry_network_error_after_relayed_text_output() {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamError, StreamOptions,
        StreamResult,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    struct PartialTextThenErrorProvider {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Provider for PartialTextThenErrorProvider {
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
            self.calls.fetch_add(1, AtomicOrdering::SeqCst);
            stream::iter(vec![
                Ok(StreamChunk::delta("already visible text")),
                Err(StreamError::Io(std::io::Error::other("stream interrupted"))),
            ])
            .boxed()
        }

        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let memory: Arc<dyn Memory> = Arc::new(NoneMemory::new());
    let shutdown = CancellationToken::new();
    let (mut deps, mut action_rx, _hooks, _temp) = build_deps(memory, shutdown);
    deps.provider = Arc::new(PartialTextThenErrorProvider {
        calls: Arc::clone(&calls),
    });
    let (binding, fixture_cleanup) =
        admit_owned_start_turn_fixture(&deps, "draft-partial-text-error", "stream the fixture reply", false)
            .await
            .expect("Q42 genuine admission prerequisite");
    let executor = EffectExecutor::new_with_deps(deps);
    executor
        .execute(Effect::StartTurn {
            provider_turn_task_id: None,
            draft_id: "draft-partial-text-error".into(),
            history: Vec::new(),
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

    let mut retry_attempts = 0_u32;
    let failed = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match action_rx.recv().await {
                Some(Action::StreamRetryAttempt { attempt, .. }) => retry_attempts = retry_attempts.max(attempt),
                Some(Action::StreamFailed { err, retryable, .. }) => break (err, retryable),
                Some(_) => {}
                None => panic!("action channel closed before StreamFailed"),
            }
        }
    })
    .await
    .expect("partial text stream must fail promptly");

    assert_eq!(
        calls.load(AtomicOrdering::SeqCst),
        1,
        "already-relayed visible text must not be replayed"
    );
    assert_eq!(retry_attempts, 0, "relayed text must not enter the retry loop");
    assert!(!failed.1, "relayed partial text cannot be retried safely");
    assert!(failed.0.contains("after model output"), "err={}", failed.0);
    finish_owned_start_turn_fixture(fixture_cleanup).await;
}

/// **S3 T3-1 Step 5**: persistent io errors → retries exhausted → StreamFailed(retryable=false).
#[tokio::test]
async fn t31_driver_network_timeout_exhausted_emits_stream_failed() {
    use crate::providers::traits::{
        ChatMessage as PMsg, ChatRequest, ChatResponse, ProviderCapabilities, StreamChunk, StreamError, StreamOptions,
        StreamResult,
    };
    use async_trait::async_trait;
    use futures::stream::{self, BoxStream, StreamExt};

    struct AlwaysIoErrProvider;
    #[async_trait]
    impl Provider for AlwaysIoErrProvider {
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
            stream::iter(vec![Err::<StreamChunk, _>(StreamError::Io(std::io::Error::other(
                "persistent network failure",
            )))])
            .boxed()
        }
        async fn warmup(&self) -> anyhow::Result<()> {
            Ok(())
        }
    }

    let memory: Arc<dyn Memory> = Arc::new(NoneMemory::new());
    let shutdown = CancellationToken::new();
    let (mut deps, mut action_rx, _hooks, _temp) = build_deps(memory, shutdown);
    deps.provider = Arc::new(AlwaysIoErrProvider);
    let fixture_deps = deps.clone();
    let fixture_cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, CancellationToken::new())
        .expect("Q42 fixture cleanup owner");
    fixture_cleanup
        .run(async {
            let executor = EffectExecutor::new_with_deps(deps);
            let binding = admit_start_turn_fixture(&fixture_deps, "draft-net-fail", "stream the fixture reply", false)
                .await
                .expect("Q42 genuine admission prerequisite");
            executor
                .execute(Effect::StartTurn {
                    provider_turn_task_id: None,
                    draft_id: "draft-net-fail".into(),
                    history: Vec::new(),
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
            // backoff = 500ms + 1s + 2s = 3.5s + RTT, with 10s of headroom.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                assert!(std::time::Instant::now() < deadline, "test deadline exceeded");
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let action = match tokio::time::timeout(remaining.min(Duration::from_secs(5)), action_rx.recv()).await {
                    Ok(Some(a)) => a,
                    Ok(None) => break,
                    Err(_) => continue,
                };
                if let Action::StreamFailed { err, retryable, .. } = action {
                    assert!(!retryable, "exhausted retries must be non-retryable");
                    assert!(err.contains("network retries exhausted"), "err={err}");
                    saw_failed = true;
                    break;
                }
            }
            assert!(saw_failed, "must emit StreamFailed after exhausting network retries");
            Ok::<_, anyhow::Error>(())
        })
        .await
        .expect("Q42 fixture cleanup");
}
