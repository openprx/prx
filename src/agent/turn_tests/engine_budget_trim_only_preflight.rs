use super::*;

/// The role sequence of a recorded request, which is what a provider
/// template sees before it sees any content.
fn role_sequence(messages: &[ChatMessage]) -> Vec<&str> {
    messages.iter().map(|message| message.role.as_str()).collect()
}

/// The preflight runs at the top of *every* iteration, so from the second
/// one on it edits a history that ends in the round just executed — and it,
/// not the mid-turn trim, decides the shape of the request the provider
/// actually receives. With compaction off its only removal is a delete-only
/// trim, and putting the request back at the tail there opens the transcript
/// with the round's `assistant` turn and trails the question behind the
/// results it triggered.
///
/// Prompt-guided half: the results block is itself a `user` message, so the
/// tail restore also lands two `user` turns side by side — the alternation
/// break [`append_corrective_aside`] folds away rather than create, and that
/// strict chat templates reject outright.
#[tokio::test]
async fn a_trim_only_preflight_opens_the_prompt_guided_second_request_on_the_question() {
    Box::pin(async {
        const QUESTION_MARKER: &str = "preflight-position-prompt-guided-marker";
        const OLDER_TURN_MARKER: &str = "preflight-position-prompt-guided-older-turn-marker";

        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(NamedLargeOutputTool {
            name: "file_read".to_string(),
            output: "mid turn tool output ".repeat(8),
        })];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let tool_specs = business_tool_specs_of(&tools_registry);
        let tool_surface = crate::agent::turn_context::measure_request_tool_surface(false, &tool_specs);

        let question = format!("{QUESTION_MARKER} Use file_read. {}", "question-bulk ".repeat(1600));
        let mut history = vec![
            ChatMessage::system("stable base system prompt"),
            ChatMessage::user(format!("{OLDER_TURN_MARKER} settled earlier")),
            ChatMessage::assistant("settled"),
            ChatMessage::user(question.clone()),
        ];
        let config = decision_sized_fixture_config(mid_turn_floor_fixture_config(
            &history,
            tool_surface,
            MID_TURN_SATURATED_SLACK_TOKENS,
        ));
        let reserved = reserve_request_tool_surface(&fixture_main_compaction(&config), tool_surface);

        let provider = RequestRecordingProvider::new(
            false,
            vec![
                prompt_guided_tool_call_response("file_read"),
                scripted_text_response("done"),
            ],
        );

        let tmp = TempDir::new().expect("test: temporary directory");
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).expect("test: sqlite memory"));
        let mut admission_config = crate::config::Config::default();
        admission_config.workspace_dir = tmp.path().to_path_buf();
        admission_config.agent.compaction = config.clone();
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_memory(
            admission_config,
            &question,
            Arc::clone(&tools_registry),
            Arc::clone(&memory),
        )
        .await;
        admission.assert_core_specs(&tool_specs);
        let runtime = admission.memory_runtime();

        let result = run_turn(
            &mut history,
            crate::agent::turn_request::TurnRequest {
                advice: None,
                channel_name: "cli",
                scope: None,
                mode: ChatMode::default(),
                silent: true,
                expose_stay_silent: false,
                multimodal: &crate::config::MultimodalConfig::default(),
                schedule: crate::agent::turn_request::TurnSchedule {
                    read_only_tool_concurrency_window: 2,
                    priority_scheduling_enabled: false,
                    low_priority_tool_names: Vec::new(),
                },
                compaction: Some(admission.compaction()),
                decision: admission.decision(),
            },
            crate::agent::turn_request::TurnServices {
                provider: &provider,
                provider_name: "ollama",
                model: "prx-local-model",
                temperature: 0.0,
                tools_registry,
                observer: &NoopObserver,
                hooks: &HookManager::new(tmp.path().to_path_buf()),
                approval: None,
                approval_resolver: None,
                runtime_adapter: Some(admission.adapter()),
                memory: runtime,
            },
            crate::agent::turn_request::TurnDelivery {
                cancellation: None,
                on_delta: None,
                on_tool_call: None,
            },
        )
        .await
        .map(|(outcome, _trace)| outcome.into_text())
        .expect("test: the turn must complete");

        assert_eq!(result, "done");
        let requests = provider.requests();
        assert_eq!(requests.len(), 2, "the fixture must reach a second iteration");
        let second = requests.get(1).expect("test: the second request was recorded");
        assert!(
            !second.iter().any(|message| message.content.contains(OLDER_TURN_MARKER)),
            "premise: the window must really have saturated, or no trim ran and this fixture says \
                 nothing about where a restore puts the request"
        );
        assert_the_trim_had_to_reach_the_question(second, &reserved);
        assert_eq!(
            role_sequence(second),
            vec!["system", "user", "assistant", "user"],
            "the question belongs above the round it triggered: the transcript must open on the \
                 user's question, not on the assistant turn that answered it"
        );
        assert!(
            second
                .get(1)
                .is_some_and(|message| message.content.contains(QUESTION_MARKER)),
            "the `user` turn opening the transcript must be the question itself"
        );
        assert!(
            !second
                .windows(2)
                .any(|pair| pair.iter().all(|message| message.role == "user")),
            "no two adjacent `user` turns: no provider in this crate coalesces them and strict chat \
                 templates reject the alternation break"
        );
    })
    .await;
}

/// The native twin. Here the round is an assistant `tool_calls` envelope
/// plus `tool` results, so the tail restore's damage is the leading
/// `assistant` turn — which the dialects that validate the opening role
/// reject — rather than an adjacent `user` pair.
#[tokio::test]
async fn a_trim_only_preflight_opens_the_native_second_request_on_the_question() {
    Box::pin(async {
        const QUESTION_MARKER: &str = "preflight-position-native-marker";
        const OLDER_TURN_MARKER: &str = "preflight-position-native-older-turn-marker";

        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(NamedLargeOutputTool {
            name: "file_read".to_string(),
            output: "mid turn tool output ".repeat(8),
        })];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let tool_specs = business_tool_specs_of(&tools_registry);
        let tool_surface = crate::agent::turn_context::measure_request_tool_surface(true, &tool_specs);

        let question = format!("{QUESTION_MARKER} Use file_read. {}", "question-bulk ".repeat(1600));
        let mut history = vec![
            ChatMessage::system("stable base system prompt"),
            ChatMessage::user(format!("{OLDER_TURN_MARKER} settled earlier")),
            ChatMessage::assistant("settled"),
            ChatMessage::user(question.clone()),
        ];
        let config = decision_sized_fixture_config(mid_turn_floor_fixture_config(
            &history,
            tool_surface,
            MID_TURN_SATURATED_SLACK_TOKENS,
        ));
        let reserved = reserve_request_tool_surface(&fixture_main_compaction(&config), tool_surface);

        let provider = RequestRecordingProvider::new(
            true,
            vec![
                ChatResponse {
                    text: None,
                    tool_calls: vec![ToolCall {
                        id: "call-1".to_string(),
                        name: "file_read".to_string(),
                        arguments: "{}".to_string(),
                    }],
                    reasoning_content: None,
                },
                scripted_text_response("done"),
            ],
        );

        let tmp = TempDir::new().expect("test: temporary directory");
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).expect("test: sqlite memory"));
        let mut admission_config = crate::config::Config::default();
        admission_config.workspace_dir = tmp.path().to_path_buf();
        admission_config.agent.compaction = config.clone();
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_memory(
            admission_config,
            &question,
            Arc::clone(&tools_registry),
            Arc::clone(&memory),
        )
        .await;
        admission.assert_core_specs(&tool_specs);
        let runtime = admission.memory_runtime();

        let result = run_turn(
            &mut history,
            crate::agent::turn_request::TurnRequest {
                advice: None,
                channel_name: "cli",
                scope: None,
                mode: ChatMode::default(),
                silent: true,
                expose_stay_silent: false,
                multimodal: &crate::config::MultimodalConfig::default(),
                schedule: crate::agent::turn_request::TurnSchedule {
                    read_only_tool_concurrency_window: 2,
                    priority_scheduling_enabled: false,
                    low_priority_tool_names: Vec::new(),
                },
                compaction: Some(admission.compaction()),
                decision: admission.decision(),
            },
            crate::agent::turn_request::TurnServices {
                provider: &provider,
                provider_name: "ollama",
                model: "prx-local-model",
                temperature: 0.0,
                tools_registry,
                observer: &NoopObserver,
                hooks: &HookManager::new(tmp.path().to_path_buf()),
                approval: None,
                approval_resolver: None,
                runtime_adapter: Some(admission.adapter()),
                memory: runtime,
            },
            crate::agent::turn_request::TurnDelivery {
                cancellation: None,
                on_delta: None,
                on_tool_call: None,
            },
        )
        .await
        .map(|(outcome, _trace)| outcome.into_text())
        .expect("test: the turn must complete");

        assert_eq!(result, "done");
        let requests = provider.requests();
        assert_eq!(requests.len(), 2, "the fixture must reach a second iteration");
        let second = requests.get(1).expect("test: the second request was recorded");
        assert!(
            !second.iter().any(|message| message.content.contains(OLDER_TURN_MARKER)),
            "premise: the window must really have saturated, or no trim ran and this fixture says \
                 nothing about where a restore puts the request"
        );
        assert_the_trim_had_to_reach_the_question(second, &reserved);
        assert_eq!(
            role_sequence(second),
            vec!["system", "user", "assistant", "tool"],
            "the question belongs above the round it triggered: the transcript must open on the \
                 user's question, not on the assistant envelope that requested the tool"
        );
        assert!(
            second
                .get(1)
                .is_some_and(|message| message.content.contains(QUESTION_MARKER)),
            "the `user` turn opening the transcript must be the question itself"
        );
        assert_eq!(
            first_orphan_tool_index(second),
            None,
            "moving the request off the tail must not strand a tool result from its envelope"
        );
    })
    .await;
}

#[tokio::test]
async fn preflight_compacts_before_provider_call_when_over_hard_limit() {
    let first_call_tokens = Arc::new(AtomicUsize::new(0));
    let provider = RecordingBudgetProvider {
        first_call_tokens: Arc::clone(&first_call_tokens),
    };
    let tools_registry: Vec<Box<dyn Tool>> = Vec::new();
    let observer = NoopObserver;
    let hooks = HookManager::new(std::env::temp_dir());
    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Switch,
        reserve_tokens: 10,
        keep_recent_messages: 2,
        max_context_tokens: 4106,
        max_context_tokens_explicit: true,
        ..crate::config::AgentCompactionConfig::default()
    };
    let mut history = vec![ChatMessage::system("sys")];
    for i in 0..24 {
        history.push(ChatMessage::user(format!("turn {i} {}", "long context ".repeat(4096))));
    }

    let available = config.max_context_tokens.checked_sub(config.reserve_tokens).unwrap();
    let fixture_main_window = available.checked_sub((available / 8).min(8192)).unwrap();
    assert_eq!(config.reserve_tokens, 10);
    assert!((available / 8).min(8192) >= 128);
    assert!(budgeted_tokens(estimate_history_tokens_with_source(&history)) > fixture_main_window);

    let workspace = TempDir::new().expect("budget fixture workspace");
    let mut admission_config = crate::config::Config::default();
    admission_config.workspace_dir = workspace.path().to_path_buf();
    admission_config.agent.compaction = config.clone();
    let tools_registry = Arc::new(tools_registry);
    let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_config(
        admission_config,
        &history.last().expect("current fixture input").content,
        Arc::clone(&tools_registry),
    )
    .await;
    assert_eq!(
        admission
            .compaction()
            .max_context_tokens
            .checked_sub(admission.compaction().reserve_tokens),
        Some(fixture_main_window),
    );
    admission.assert_selected_specs(&[]);

    let result = run_turn(
        &mut history,
        crate::agent::turn_request::TurnRequest {
            advice: None,
            channel_name: "cli",
            scope: None,
            mode: ChatMode::default(),
            silent: true,
            expose_stay_silent: false,
            multimodal: &crate::config::MultimodalConfig::default(),
            schedule: crate::agent::turn_request::TurnSchedule {
                read_only_tool_concurrency_window: 2,
                priority_scheduling_enabled: false,
                low_priority_tool_names: Vec::new(),
            },
            compaction: Some(admission.compaction()),
            decision: admission.decision(),
        },
        crate::agent::turn_request::TurnServices {
            provider: &provider,
            provider_name: "ollama",
            model: "prx-local-model",
            temperature: 0.0,
            tools_registry,
            observer: &observer,
            hooks: &hooks,
            approval: None,
            approval_resolver: None,
            runtime_adapter: Some(admission.adapter()),
            memory: ToolLoopMemory::none(),
        },
        crate::agent::turn_request::TurnDelivery {
            cancellation: None,
            on_delta: None,
            on_tool_call: None,
        },
    )
    .await
    .map(|(outcome, _trace)| outcome.into_text())
    .expect("preflight should keep provider call within budget");

    assert_eq!(result, "done");
    // Changed with the current-request floor. One fixture turn is larger
    // than the main window on its own, and the last of them is
    // this turn's request: the preflight frees everything else and keeps
    // it, so the bound is the window plus exactly that request instead of
    // the window alone.
    let current_request_tokens = budgeted_tokens(estimate_history_tokens_with_source(&[ChatMessage::user(format!(
        "turn 23 {}",
        "long context ".repeat(4096)
    ))]));
    assert!(current_request_tokens > fixture_main_window);
    assert!(
        !history.iter().any(|message| message.content.starts_with("turn 0 ")),
        "the older turns must still be compacted away before the provider is reached"
    );
    assert!(
        history.iter().any(|message| message.content.starts_with("turn 23 ")),
        "the current turn's request must reach the provider"
    );
    assert!(
        first_call_tokens.load(Ordering::SeqCst) <= fixture_main_window.saturating_add(current_request_tokens),
        "first provider call must be the main hard limit plus at most the current request"
    );
}

#[tokio::test]
async fn off_mode_preflight_trims_without_silent_summary() {
    let first_call_tokens = Arc::new(AtomicUsize::new(0));
    let provider = RecordingBudgetProvider {
        first_call_tokens: Arc::clone(&first_call_tokens),
    };
    let tools_registry: Vec<Box<dyn Tool>> = Vec::new();
    let observer = NoopObserver;
    let hooks = HookManager::new(std::env::temp_dir());
    let config = crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Off,
        reserve_tokens: 10,
        keep_recent_messages: 2,
        max_context_tokens: 4106,
        max_context_tokens_explicit: true,
        ..crate::config::AgentCompactionConfig::default()
    };
    let mut history = vec![ChatMessage::system("sys")];
    for i in 0..24 {
        history.push(ChatMessage::user(format!(
            "turn {i} {}",
            "long context ".repeat(if i == 23 { 40 } else { 400 })
        )));
    }

    let available = config.max_context_tokens.checked_sub(config.reserve_tokens).unwrap();
    let fixture_main_window = available.checked_sub((available / 8).min(8192)).unwrap();
    assert_eq!(config.reserve_tokens, 10);
    assert!((available / 8).min(8192) >= 128);
    assert!(budgeted_tokens(estimate_history_tokens_with_source(&history)) > fixture_main_window);
    let current_request_tokens = budgeted_tokens(estimate_history_tokens_with_source(&[history
        .last()
        .expect("current request")
        .clone()]));
    assert!(current_request_tokens <= fixture_main_window);

    let workspace = TempDir::new().expect("budget fixture workspace");
    let mut admission_config = crate::config::Config::default();
    admission_config.workspace_dir = workspace.path().to_path_buf();
    admission_config.agent.compaction = config.clone();
    let tools_registry = Arc::new(tools_registry);
    let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_config(
        admission_config,
        &history.last().expect("current fixture input").content,
        Arc::clone(&tools_registry),
    )
    .await;
    assert_eq!(
        admission
            .compaction()
            .max_context_tokens
            .checked_sub(admission.compaction().reserve_tokens),
        Some(fixture_main_window),
    );
    admission.assert_selected_specs(&[]);

    let result = run_turn(
        &mut history,
        crate::agent::turn_request::TurnRequest {
            advice: None,
            channel_name: "cli",
            scope: None,
            mode: ChatMode::default(),
            silent: true,
            expose_stay_silent: false,
            multimodal: &crate::config::MultimodalConfig::default(),
            schedule: crate::agent::turn_request::TurnSchedule {
                read_only_tool_concurrency_window: 2,
                priority_scheduling_enabled: false,
                low_priority_tool_names: Vec::new(),
            },
            compaction: Some(admission.compaction()),
            decision: admission.decision(),
        },
        crate::agent::turn_request::TurnServices {
            provider: &provider,
            provider_name: "ollama",
            model: "prx-local-model",
            temperature: 0.0,
            tools_registry,
            observer: &observer,
            hooks: &hooks,
            approval: None,
            approval_resolver: None,
            runtime_adapter: Some(admission.adapter()),
            memory: ToolLoopMemory::none(),
        },
        crate::agent::turn_request::TurnDelivery {
            cancellation: None,
            on_delta: None,
            on_tool_call: None,
        },
    )
    .await
    .map(|(outcome, _trace)| outcome.into_text())
    .expect("off-mode preflight should trim without summary");

    assert_eq!(result, "done");
    assert!(
        first_call_tokens.load(Ordering::SeqCst) <= fixture_main_window,
        "off-mode first provider call must be below the main hard limit"
    );
    assert!(
        history
            .iter()
            .all(|message| !message.content.contains("[Context compacted at")),
        "Off mode must not silently insert a compaction summary"
    );
}

/// Chat provider for the skill-rebuild scenario. It serves the tool loop's
/// `chat` calls from a script, answers the compaction summarizer's
/// `chat_with_system` calls with a summary that carries the required
/// sections, and records every request it is given: a tool-loop request as
/// its messages, a summarizer call as its system prompt and input.
struct SkillRebuildProvider {
    responses: Arc<Mutex<VecDeque<ChatResponse>>>,
    requests: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
}

impl SkillRebuildProvider {
    fn requests(&self) -> Vec<Vec<ChatMessage>> {
        self.requests.lock().expect("test: request log lock").clone()
    }
}

/// The opening of the handoff summary's system prompt
/// (`context::reduce::handoff_summary`).
const HANDOFF_SUMMARY_SYSTEM_OPENING: &str = "You write the summary of a conversation";

/// The scripted handoff summary text.
const SKILL_REBUILD_SUMMARY: &str = "## Decisions\nnone\n## Open TODOs\nnone\n## Constraints/Rules\nnone\n\
     ## Pending user asks\nnone\n## Exact identifiers\nnone\n## Progress\nnone\n## Critical Context\nnone";

/// The scenario is three scripted provider calls and one local compaction.
/// Anything past this is a hang, not a slow machine.
const SKILL_REBUILD_TEST_DEADLINE: Duration = Duration::from_secs(30);

#[async_trait]
impl Provider for SkillRebuildProvider {
    fn capabilities(&self) -> crate::providers::traits::ProviderCapabilities {
        crate::providers::traits::ProviderCapabilities {
            native_tool_calling: true,
            vision: false,
        }
    }

    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        self.requests.lock().expect("test: request log lock").push(vec![
            ChatMessage::system(system_prompt.unwrap_or_default()),
            ChatMessage::user(message),
        ]);
        Ok(SKILL_REBUILD_SUMMARY.to_string())
    }

    async fn chat(&self, request: ChatRequest<'_>, _model: &str, _temperature: f64) -> anyhow::Result<ChatResponse> {
        self.requests
            .lock()
            .expect("test: request log lock")
            .push(request.messages.to_vec());
        self.responses
            .lock()
            .expect("test: response script lock")
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("test: the scripted provider ran out of responses"))
    }
}

/// The turn advertises skill metadata that `skill_read` cannot serve (the
/// registry has no `skill_read`), so the metadata is suppressed on every
/// iteration. The first tool round takes the turn into a second iteration,
/// and the window is saturated there, so the per-provider preflight runs a
/// durable switch (the summary mode is gone, 58cc67aae) over the stored
/// earlier turn and rebuilds the provider view from the canonical history. A
/// regression that re-derives the view without the suppression restores the
/// metadata into that rebuilt request.
#[tokio::test]
async fn skill_metadata_stays_suppressed_across_an_in_turn_rebuild() {
    tokio::time::timeout(
        SKILL_REBUILD_TEST_DEADLINE,
        Box::pin(async {
            const SKILLS_BLOCK: &str = "## Available Skills\n<available_skills>\n<skill name=\"pdf\">Read PDF files.</skill>\n</available_skills>";
            const OLDER_TURN_MARKER: &str = "skill-rebuild-older-turn-marker";
            const QUESTION_MARKER: &str = "skill-rebuild-question-marker";

            let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(NamedLargeOutputTool {
                name: "file_read".to_string(),
                output: "mid turn tool output ".repeat(8),
            })];
            let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
            let tool_specs = business_tool_specs_of(&tools_registry);
            let tool_surface = crate::agent::turn_context::measure_request_tool_surface(true, &tool_specs);

            let question = format!("{QUESTION_MARKER} Use file_read. {}", "question-bulk ".repeat(1600));
            let mut history = vec![
                ChatMessage::system(format!("stable base system prompt\n{SKILLS_BLOCK}")),
                ChatMessage::user(format!("{OLDER_TURN_MARKER} settled earlier")),
                ChatMessage::assistant("settled"),
                ChatMessage::user(question.clone()),
            ];
            // The window is sized on the view the first request sends, which has
            // the metadata suppressed, so the first iteration fits and the tool
            // round is what pushes the second one over.
            let mut first_view = history.clone();
            crate::agent::runtime_prompt::suppress_unreadable_skill_metadata(&mut first_view);
            let mut config = decision_sized_fixture_config(mid_turn_floor_fixture_config(
                &first_view,
                tool_surface,
                MID_TURN_SATURATED_SLACK_TOKENS,
            ));
            config.mode = crate::config::AgentCompactionMode::Switch;
            let reserved = reserve_request_tool_surface(&fixture_main_compaction(&config), tool_surface);
            assert!(
                !plan_context_budget(&first_view, &reserved, PRE_TURN_FLUSH_THRESHOLD).over_hard_limit,
                "premise: the first iteration must fit the reserved window, or the compaction would run before any tool round"
            );

            let provider = SkillRebuildProvider {
                responses: Arc::new(Mutex::new(VecDeque::from([
                    ChatResponse {
                        text: None,
                        tool_calls: vec![ToolCall {
                            id: "call-1".to_string(),
                            name: "file_read".to_string(),
                            arguments: "{}".to_string(),
                        }],
                        reasoning_content: None,
                    },
                    scripted_text_response("done"),
                ]))),
                requests: Arc::new(Mutex::new(Vec::new())),
            };

            let tmp = TempDir::new().expect("test: temporary directory");
            let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).expect("test: sqlite memory"));
            let mut admission_config = crate::config::Config::default();
            admission_config.workspace_dir = tmp.path().to_path_buf();
            admission_config.agent.compaction = config.clone();
            let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_memory(
                admission_config,
                &question,
                Arc::clone(&tools_registry),
                Arc::clone(&memory),
            )
            .await;
            admission.assert_core_specs(&tool_specs);
            // The switch folds the earlier exchange, so it is stored as the
            // rows its handoff references.
            let switch_envelope =
                crate::runtime::envelope::RuntimeEnvelope::agent("workspace-skill-rebuild", "run-skill-rebuild");
            let switch_fabric = crate::memory::MemoryFabric::new(Arc::clone(&memory), "workspace-skill-rebuild");
            switch_fabric
                .record_inbound_user_message(
                    switch_envelope.message_scope(),
                    format!("{OLDER_TURN_MARKER} settled earlier"),
                    Some("skill-rebuild-older-turn".to_string()),
                    None,
                )
                .await
                .expect("test: record the earlier user row");
            switch_fabric
                .record_assistant_message(switch_envelope.message_scope(), "settled".to_string())
                .await
                .expect("test: record the earlier assistant row");
            let runtime = admission
                .memory_runtime()
                .with_ingest(crate::agent::document_ingest::DocumentIngestRuntime::from_envelope(
                    Arc::clone(&memory),
                    &switch_envelope,
                ));

            let result = run_turn(
                &mut history,
                crate::agent::turn_request::TurnRequest {
                    advice: None,
                    channel_name: "cli",
                    scope: None,
                    mode: ChatMode::default(),
                    silent: true,
                    expose_stay_silent: false,
                    multimodal: &crate::config::MultimodalConfig::default(),
                    schedule: crate::agent::turn_request::TurnSchedule {
                        read_only_tool_concurrency_window: 2,
                        priority_scheduling_enabled: false,
                        low_priority_tool_names: Vec::new(),
                    },
                    compaction: Some(admission.compaction()),
                    decision: admission.decision(),
                },
                crate::agent::turn_request::TurnServices {
                    provider: &provider,
                    provider_name: "ollama",
                    model: "prx-local-model",
                    temperature: 0.0,
                    tools_registry,
                    observer: &NoopObserver,
                    hooks: &HookManager::new(tmp.path().to_path_buf()),
                    approval: None,
                    approval_resolver: None,
                    runtime_adapter: Some(admission.adapter()),
                    memory: runtime,
                },
                crate::agent::turn_request::TurnDelivery {
                    cancellation: None,
                    on_delta: None,
                    on_tool_call: None,
                },
            )
            .await
            .map(|(outcome, _trace)| outcome.into_text())
            .expect("test: the turn must complete");

            assert_eq!(result, "done", "the turn must finish with the model's answer after the rebuild");
            // `history` is the provider view written back by the rebuild, so the
            // canonical metadata is not visible here; the requests are the evidence.
            let requests = provider.requests();
            let summarizer_calls = requests
                .iter()
                .filter(|request| {
                    request
                        .first()
                        .is_some_and(|message| message.content.starts_with(HANDOFF_SUMMARY_SYSTEM_OPENING))
                })
                .count();
            assert_eq!(
                summarizer_calls,
                1,
                "the fixture must run one durable switch with its handoff summary, or the rebuild path never ran \
                 (provider requests: {})",
                requests.len()
            );
            assert_eq!(
                requests.len(),
                3,
                "expected the first tool-loop request, one handoff summary call and the rebuilt second tool-loop request"
            );
            for (index, request) in requests.iter().enumerate() {
                assert!(
                    !request
                        .iter()
                        .any(|message| message.content.contains("<available_skills>")),
                    "provider request {index} carries skill metadata that skill_read cannot serve"
                );
            }
            let rebuilt = requests.last().expect("test: the rebuilt request was recorded");
            assert!(
                rebuilt
                    .iter()
                    .any(|message| message.content.contains("[context_handoff]")),
                "the second tool-loop request must be built from the durable handoff the rebuild applied"
            );
        }),
    )
    .await
    .expect("test: the skill-metadata rebuild scenario must finish within its deadline");
}
