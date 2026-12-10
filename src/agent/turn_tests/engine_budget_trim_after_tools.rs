use super::*;

/// The mid-turn trim that runs after a tool round has to aim at the same
/// reserved window the preflight aims at. Trimming against the unreserved
/// window undoes the reservation, and the next iteration's preflight then
/// has to compact history the trim could have shortened for free.
#[tokio::test]
async fn the_mid_turn_trim_after_a_tool_round_aims_at_the_reserved_window() {
    // Q45: Post-tool-round trimming uses the reserved context window.
    Box::pin(async {
        // The same admitted tool supplies the wide schema and the large result,
        // so the reserved surface is the surface that actually executes.
        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(
            WideSchemaTool::with_fields("file_read", 1).with_output("mid turn tool output ".repeat(100)),
        )];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let tool_specs = business_tool_specs_of(&tools_registry);
        let payload_tokens =
            budgeted_tokens(crate::agent::turn_context::measure_native_tool_payload(&tool_specs).measurement);
        let appended_tokens = compiled_instruction_tokens(&tool_specs);

        // The window holds the history and the whole published tool surface,
        // with nothing to spare: the first iteration fits exactly, and only the
        // tool round pushes it over.
        let mut history = context_budget_fixture_history(payload_tokens.saturating_mul(2));
        history
            .last_mut()
            .expect("current fixture input")
            .content
            .push_str(" Use file_read.");
        let oldest_turn = history
            .get(1)
            .map(|message| message.content.clone())
            .expect("test: the fixture must have a message the trim can free");
        let config = crate::config::AgentCompactionConfig {
            // Summary compaction is what an over-budget preflight reaches for,
            // and the mark it leaves in history is what makes the difference
            // observable from outside the loop.
            mode: crate::config::AgentCompactionMode::Switch,
            ..decision_sized_fixture_config(context_budget_fixture_config(
                &history,
                payload_tokens.saturating_add(appended_tokens),
            ))
        };
        assert!(
            !plan_context_budget(&history, &config, PRE_TURN_FLUSH_THRESHOLD).over_hard_limit,
            "the fixture history must fit the window on its own"
        );

        let provider = NativeScriptedProvider::new(vec![
            ChatResponse {
                text: None,
                tool_calls: vec![ToolCall {
                    id: "call-1".to_string(),
                    name: "file_read".to_string(),
                    arguments: "{}".to_string(),
                }],
                reasoning_content: None,
            },
            ChatResponse {
                text: Some("done".to_string()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            },
        ]);

        // The admitted tool must produce the large result that fills the round;
        // reuse the same durable backend and source scope throughout.
        let tmp = TempDir::new().expect("test: temporary directory");
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).expect("test: sqlite memory"));
        let mut admission_config = crate::config::Config::default();
        admission_config.workspace_dir = tmp.path().to_path_buf();
        admission_config.agent.compaction = config.clone();
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_memory(
            admission_config,
            &history.last().expect("current fixture input").content,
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
        .expect("the turn must complete");

        assert_eq!(result, "done");
        assert!(
            !history
                .iter()
                .any(|message| message.content.starts_with("[Context compacted at")),
            "the mid-turn trim already had the room; the next preflight must not have to compact"
        );
        // Beside the absence assertion: the trim has to have actually run, or
        // the fixture could pass by never reaching it at all.
        assert!(
            !history.iter().any(|message| message.content == oldest_turn),
            "the mid-turn trim must have freed the oldest turn against the reserved window"
        );
    })
    .await;
}

/// A tool payload larger than the whole configured window drives the usable
/// input window to zero, and every trim below it then removes messages
/// until it hits a floor. The current turn's user message is the request
/// itself and is never part of what may be freed: answering a question that
/// is no longer in the transcript is worse than serving an over-budget
/// request, which the provider-side overflow retry already covers.
#[tokio::test]
async fn an_oversized_tool_payload_never_trims_away_the_current_user_message() {
    // Q45: Oversized schema budgeting retains current user message.
    Box::pin(async {
        const CURRENT_TURN_MARKER: &str = "current-turn-request-marker: use file_read";

        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(WideSchemaTool::new("file_read"))];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let tool_specs = business_tool_specs_of(&tools_registry);
        let payload_tokens =
            budgeted_tokens(crate::agent::turn_context::measure_native_tool_payload(&tool_specs).measurement);

        let mut history = context_budget_fixture_history(payload_tokens / 8);
        history.push(ChatMessage::user(CURRENT_TURN_MARKER));
        let config = crate::config::AgentCompactionConfig {
            mode: crate::config::AgentCompactionMode::Switch,
            reserve_tokens: CONTEXT_BUDGET_FIXTURE_RESERVE_TOKENS,
            keep_recent_messages: 2,
            max_context_tokens: payload_tokens / 2,
            max_context_tokens_explicit: true,
            ..crate::config::AgentCompactionConfig::default()
        };
        assert!(
            payload_tokens > config.max_context_tokens,
            "the fixture schemas alone must exceed the whole configured window"
        );

        let calls = Arc::new(AtomicUsize::new(0));
        let max_request_tokens = Arc::new(AtomicUsize::new(0));
        let provider = NativeToolProvider::recording("done", &calls, &max_request_tokens);

        let workspace = TempDir::new().expect("budget fixture workspace");
        let mut admission_config = crate::config::Config::default();
        admission_config.workspace_dir = workspace.path().to_path_buf();
        admission_config.agent.compaction = config.clone();
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_config(
            admission_config,
            &history.last().expect("current fixture input").content,
            Arc::clone(&tools_registry),
        )
        .await;
        admission.assert_core_specs(&tool_specs);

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
                hooks: &HookManager::new(std::env::temp_dir()),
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
        .expect("an unfittable request keeps the existing provider-side fallback, not a new rejection");

        assert_eq!(result, "done");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "there is no context-budget rejection path: the provider is still reached"
        );
        assert!(
            history
                .iter()
                .any(|message| message.role == "user" && message.content.contains(CURRENT_TURN_MARKER)),
            "the current turn's user message must survive a window too small to hold the schemas"
        );
    })
    .await;
}

/// The tool schemas and the appended prompt sections have already taken
/// their share of the window when a tool result is written into history, so
/// the inline cap has to be planned on the same reserved window the
/// preflight and the mid-turn trim are planned on.
#[tokio::test]
async fn the_inline_tool_result_budget_aims_at_the_reserved_window() {
    // Q45: Inline tool-result trimming respects reserved context window.
    Box::pin(async {
        const INLINE_MARKER: &str = "inline-budget-probe-marker";
        /// Room left over once the published tool surface is reserved.
        const RESERVED_SLACK_TOKENS: usize = 400;

        let output = format!("{INLINE_MARKER} {}", "inline budget payload ".repeat(45));
        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(
            WideSchemaTool::with_wide_description("file_read").with_output(output.clone()),
        )];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let tool_specs = business_tool_specs_of(&tools_registry);
        let tool_surface = crate::agent::turn_context::measure_request_tool_surface(true, &tool_specs);
        let surface_tokens = budgeted_request_tool_tokens(tool_surface);

        let mut history = context_budget_fixture_history(surface_tokens / 8);
        let config = context_budget_fixture_config(&history, surface_tokens.saturating_add(RESERVED_SLACK_TOKENS));
        let reserved = reserve_request_tool_surface(&config, tool_surface);
        assert!(
            output.len() <= tool_result_inline_budget_for_history("file_read", &history, Some(&config)),
            "the unreserved window would have kept the whole result inline"
        );
        assert!(
            output.len() > tool_result_inline_budget_for_history("file_read", &history, Some(&reserved)),
            "the reserved window must not have room for the whole result"
        );

        let provider = NativeScriptedProvider::new(vec![
            ChatResponse {
                text: None,
                tool_calls: vec![ToolCall {
                    id: "call-1".to_string(),
                    name: "file_read".to_string(),
                    arguments: "{}".to_string(),
                }],
                reasoning_content: None,
            },
            ChatResponse {
                text: Some("done".to_string()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            },
        ]);

        // The tool has to really execute: a loop with no durable ledger refuses
        // execution and leaves a one-line error in place of the result.
        let tmp = TempDir::new().expect("test: temporary directory");
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).expect("test: sqlite memory"));
        let mut admission_config = crate::config::Config::default();
        admission_config.workspace_dir = tmp.path().to_path_buf();
        admission_config.agent.compaction = config.clone();
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_memory(
            admission_config,
            &history.last().expect("current fixture input").content,
            Arc::clone(&tools_registry),
            Arc::clone(&memory),
        )
        .await;
        admission.assert_core_specs(&tool_specs);
        // A document reference is written only for an output the turn stored
        // (574119729), so the turn has a durable ingest scope.
        let runtime = admission.memory_runtime_with_ingest();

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
        let inline = history
            .iter()
            .find(|message| message.content.contains(INLINE_MARKER))
            .expect("test: the tool result must still be in history");
        assert!(
            inline.content.contains("[document_ingest_ref]"),
            "the reserved window has no room for the whole result, so it must be capped"
        );
        assert!(
            !inline.content.contains(&output),
            "a capped result carries a preview and a reference, not the whole payload"
        );
    })
    .await;
}

/// Room the control fixture leaves: more than a whole tool round, so the
/// mid-turn trim never fires and history must come out untouched.
const MID_TURN_UNSATURATED_SLACK_TOKENS: usize = 4_096;

/// The preflight's request floor only guards the top of an iteration. The
/// trim that runs *after* a tool round had no floor at all, so on a
/// saturated window it deleted the turn's question before the next
/// iteration's preflight could capture it — and from there the model went on
/// working without ever seeing what it was asked.
///
/// Prompt-guided half: the round comes back as a `[Tool results]` user
/// block, so once the question is gone nothing in history resembles it and
/// no later floor can reconstruct it.
#[tokio::test]
async fn the_mid_turn_trim_keeps_a_prompt_guided_request_for_the_next_iteration() {
    Box::pin(async {
        const QUESTION_MARKER: &str = "mid-turn-prompt-guided-request-marker";
        const OLDER_TURN_MARKER: &str = "mid-turn-prompt-guided-older-turn-marker";

        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(NamedLargeOutputTool {
            name: "file_read".to_string(),
            output: "mid turn tool output ".repeat(8),
        })];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let tool_specs = business_tool_specs_of(&tools_registry);
        let tool_surface = crate::agent::turn_context::measure_request_tool_surface(false, &tool_specs);

        let question = format!("{QUESTION_MARKER} Use file_read. {}", "question-bulk ".repeat(1600));
        // A small older exchange ahead of the question. The trim frees it before
        // it reaches the question, so its absence from the second request is what
        // proves the window really saturated and the trim really ran.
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
        assert!(
            !plan_context_budget(&history, &reserved, PRE_TURN_FLUSH_THRESHOLD).over_hard_limit,
            "the fixture's first iteration must fit the reserved window, or the trim under test \
                 never has a request to protect"
        );

        let provider = RequestRecordingProvider::new(
            false,
            vec![
                prompt_guided_tool_call_response("file_read"),
                scripted_text_response("done"),
            ],
        );

        // Reuse the actual memory backend for admission and the tool result,
        // so the round is produced in the same source-owned execution scope.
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
        let first = requests.first().expect("test: the first request was recorded");
        assert!(
            first
                .iter()
                .any(|message| message.role == "user" && message.content.contains(QUESTION_MARKER)),
            "premise: the first iteration carried the question"
        );

        let second = requests.get(1).expect("test: the second request was recorded");
        assert!(
            !second.iter().any(|message| message.content.contains(OLDER_TURN_MARKER)),
            "premise: the window must really have saturated. The older exchange is what the trim \
                 frees before it reaches the question, so if it is still in the second request no trim \
                 ran and this fixture proves nothing about the floor"
        );
        assert_the_trim_had_to_reach_the_question(second, &reserved);
        assert_eq!(
            second
                .iter()
                .filter(|message| message.role == "user" && message.content.contains(QUESTION_MARKER))
                .count(),
            1,
            "the mid-turn trim deleted the turn's question, so the second iteration asks the model to \
                 continue a turn whose request is no longer in the transcript — and it must come back \
                 exactly once, never duplicated by a second floor"
        );
        assert!(
            second.iter().any(|message| message
                .content
                .contains(crate::agent::turn_contracts::TOOL_RESULTS_PREFIX)),
            "the round the model just paid for must still be in the request beside the question"
        );
    })
    .await;
}

/// The native-mode twin. Here the round is an assistant `tool_calls`
/// envelope followed by `tool` results, so beside the question the request
/// has a pairing invariant to keep: no restored message may fall between an
/// envelope and the results answering it.
#[tokio::test]
async fn the_mid_turn_trim_keeps_a_native_request_and_its_tool_round_paired() {
    Box::pin(async {
        const QUESTION_MARKER: &str = "mid-turn-native-request-marker";
        const OLDER_TURN_MARKER: &str = "mid-turn-native-older-turn-marker";

        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(NamedLargeOutputTool {
            name: "file_read".to_string(),
            output: "mid turn tool output ".repeat(8),
        })];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let tool_specs = business_tool_specs_of(&tools_registry);
        let tool_surface = crate::agent::turn_context::measure_request_tool_surface(true, &tool_specs);

        let question = format!("{QUESTION_MARKER} Use file_read. {}", "question-bulk ".repeat(1600));
        // Same older exchange as the prompt-guided twin, for the same reason: it
        // is freed before the question, so its absence proves the trim ran.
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
        assert!(
            !plan_context_budget(&history, &reserved, PRE_TURN_FLUSH_THRESHOLD).over_hard_limit,
            "the fixture's first iteration must fit the reserved window, or the trim under test \
                 never has a request to protect"
        );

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
            "premise: the window must really have saturated. The older exchange is what the trim \
                 frees before it reaches the question, so if it is still in the second request no trim \
                 ran and this fixture proves nothing about the floor"
        );
        assert_the_trim_had_to_reach_the_question(second, &reserved);
        assert_eq!(
            second
                .iter()
                .filter(|message| message.content.contains(QUESTION_MARKER))
                .count(),
            1,
            "the turn's question must reach the second iteration exactly once"
        );
        assert!(
            second.iter().any(|message| message.role == "tool"),
            "the round the model just paid for must still be in the request beside the question"
        );
        assert_eq!(
            first_orphan_tool_index(second),
            None,
            "no restored message may strand a tool result from the envelope that requested it"
        );
        let envelope_index = second
            .iter()
            .position(|message| message.role == "assistant" && is_tool_roundtrip_companion(message))
            .expect("test: the assistant tool_calls envelope must still be in the request");
        assert_eq!(
            second.get(envelope_index.saturating_add(1)).map(|m| m.role.as_str()),
            Some("tool"),
            "the assistant tool_calls envelope must be immediately followed by its results"
        );
    })
    .await;
}

/// The control. On a window with room to spare the mid-turn trim does not
/// run, and the floor must therefore change nothing at all: no second copy
/// of the request, no message moved, nothing freed.
#[tokio::test]
async fn an_unsaturated_mid_turn_window_leaves_history_exactly_as_it_was() {
    Box::pin(async {
        // Q45: Unsaturated context window preserves history unchanged.
        Box::pin(async {
            const QUESTION_MARKER: &str = "mid-turn-control-request-marker";
            const OLDER_TURN_MARKER: &str = "mid-turn-control-older-turn-marker";

            let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(NamedLargeOutputTool {
                name: "file_read".to_string(),
                output: "mid turn tool output ".repeat(8),
            })];
            let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
            let tool_specs = business_tool_specs_of(&tools_registry);
            let tool_surface = crate::agent::turn_context::measure_request_tool_surface(false, &tool_specs);

            let question = format!("{QUESTION_MARKER} Use file_read. {}", "question-bulk ".repeat(200));
            // The same fixture the two saturated tests use, so the contrast is the
            // window and nothing else: here the older exchange must still be there.
            let mut history = vec![
                ChatMessage::system("stable base system prompt"),
                ChatMessage::user(format!("{OLDER_TURN_MARKER} settled earlier")),
                ChatMessage::assistant("settled"),
                ChatMessage::user(question.clone()),
            ];
            let config = mid_turn_floor_fixture_config(&history, tool_surface, MID_TURN_UNSATURATED_SLACK_TOKENS);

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
            assert_eq!(
                history
                    .iter()
                    .filter(|message| message.content.contains(QUESTION_MARKER))
                    .count(),
                1,
                "an untriggered trim must not leave a second copy of the request behind"
            );
            assert_eq!(
                history.first().map(|message| message.role.as_str()),
                Some("system"),
                "nothing may be inserted above the system prompt"
            );
            assert!(
                history
                    .iter()
                    .any(|message| message.content.contains(OLDER_TURN_MARKER)),
                "an untriggered trim frees nothing, so the older exchange the saturated fixtures lose \
                     must still be here"
            );
            assert_eq!(
                history.get(3).map(|message| message.content.as_str()),
                Some(question.as_str()),
                "the request must still be exactly where the turn put it"
            );
            assert_eq!(
                history.get(4).map(|message| message.role.as_str()),
                Some("assistant"),
                "the round must follow the request in the order the loop wrote it"
            );
            assert!(
                history.get(5).is_some_and(|message| message.role == "user"
                    && message
                        .content
                        .starts_with(crate::agent::turn_contracts::TOOL_RESULTS_PREFIX)),
                "the tool results must still follow the assistant turn that asked for them"
            );
        })
        .await;
    })
    .await;
}
