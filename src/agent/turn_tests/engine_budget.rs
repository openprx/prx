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
use crate::agent::turn_tests::business_tool_specs_of;

/// The only part of the appended prompt sections the preflight cannot pin
/// exactly. `CompiledToolContext::apply_to_messages` joins them onto the
/// system message with a blank line, so the outgoing text is one `\n\n`
/// longer than the text that was budgeted, and the two token streams meet
/// at a boundary a standalone measurement cannot see. One token of join,
/// doubled when the character heuristic is the estimator in play.
const APPENDED_SECTION_JOIN_SLACK_TOKENS: usize = 2 * TOKEN_HEURISTIC_BUDGET_MULTIPLIER;

/// Tokens the compiled snapshot appends to the system prompt, measured the
/// way a fixture can measure them: through the same `apply_to_messages`
/// the request itself goes through, onto an empty system message. Slightly
/// above the production measurement, which tokenizes the sections on their
/// own, by the probe message's role and framing.
fn compiled_instruction_tokens(tool_specs: &[crate::tools::ToolSpec]) -> usize {
    let compiled = crate::agent::turn_context::CompiledToolContext::new(true, tool_specs.to_vec());
    let mut probe = vec![ChatMessage::system(String::new())];
    compiled.apply_to_messages(&mut probe);
    budgeted_tokens(estimate_history_tokens_with_source(&probe))
}

// Q58 fixture sizing preserves the intended main-request window while
// retaining the production decision reservation and original response reserve.
fn decision_sized_fixture_config(
    mut config: crate::config::AgentCompactionConfig,
) -> crate::config::AgentCompactionConfig {
    let main_window = config.max_context_tokens.checked_sub(config.reserve_tokens).unwrap();
    let mut available = main_window;
    while available - (available / 8).min(8192) < main_window {
        available = available.checked_add(1).unwrap();
    }
    let decision_tokens = (available / 8).min(8192);
    assert!(
        decision_tokens >= 137,
        "fixture must fund the observed candidate estimates"
    );
    assert_eq!(available - decision_tokens, main_window);
    config.max_context_tokens = available.checked_add(config.reserve_tokens).unwrap();
    config
}

fn fixture_main_compaction(config: &crate::config::AgentCompactionConfig) -> crate::config::AgentCompactionConfig {
    let mut main = config.clone();
    let available = main.max_context_tokens.checked_sub(main.reserve_tokens).unwrap();
    main.reserve_tokens = main.reserve_tokens.checked_add((available / 8).min(8192)).unwrap();
    main
}

#[tokio::test]
async fn configured_extra_token_ratio_caps_real_turn_admission() {
    let workspace = TempDir::new().expect("budget fixture workspace");
    let mut config = crate::config::Config::default();
    config.workspace_dir = workspace.path().to_path_buf();
    config.agent.compaction.max_context_tokens = 32_768;
    config.agent.compaction.max_context_tokens_explicit = true;
    config.agent.compaction.reserve_tokens = 4_096;
    config.decision_engine.token_ratio_limit = 0.01;

    let tools_registry: Arc<Vec<Box<dyn Tool>>> = Arc::new(Vec::new());
    let admission =
        crate::agent::turn_tests::admission::AdmittedTurn::with_config(config, "Explain `2 + 2`.", tools_registry)
            .await;

    let baseline_tokens = 32_768_usize - 4_096;
    let ratio_limit = ((baseline_tokens as f64) * f64::from(0.01_f32)).floor() as usize;
    assert_eq!(ratio_limit, 286, "fixture must exercise the configured ratio cap");
    assert!(ratio_limit < baseline_tokens / 8, "the ratio must be the active cap");
    assert_eq!(admission.compaction().reserve_tokens, 4_096 + ratio_limit);
    assert_eq!(
        admission
            .compaction()
            .max_context_tokens
            .checked_sub(admission.compaction().reserve_tokens),
        Some(baseline_tokens - ratio_limit),
        "the production admission must reserve no more than the configured extra-token ratio"
    );
}

/// A history that fits the window on its own can still overrun it once the
/// native tool schemas are appended to the same request. The budget has to
/// account for them before the provider is reached, not after.
#[tokio::test]
async fn context_budget_counts_native_tool_schemas_before_provider_call() {
    // Q45: Native schemas participate in request token budgeting.
    Box::pin(async {
        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(WideSchemaTool::with_fields("file_read", 16))];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let tool_specs = business_tool_specs_of(&tools_registry);
        let tool_payload = crate::agent::turn_context::measure_native_tool_payload(&tool_specs);
        let tool_tokens = budgeted_tokens(tool_payload.measurement);

        // Four times the schema payload, so trimming can still bring the whole
        // request under the window instead of the schemas alone overrunning it.
        let mut history = context_budget_fixture_history(tool_tokens.saturating_mul(4));
        history
            .last_mut()
            .expect("current fixture input")
            .content
            .push_str(" Use file_read.");
        let original_len = history.len();
        let config = context_budget_fixture_config(&history, tool_tokens / 2);
        let usable_window = config.max_context_tokens.saturating_sub(config.reserve_tokens);
        // Q53: scale the paired schemas and history together, retaining the same
        // headroom formula and response reserve. The real decision slice is capped
        // at 8192 and the loopback plan splits that slice across two possible sends.
        let decision_tokens = (usable_window / 8).min(8192);
        assert_eq!(
            decision_tokens, 8192,
            "scaled fixture must reach the existing decision reservation cap"
        );
        assert_eq!(config.reserve_tokens, CONTEXT_BUDGET_FIXTURE_RESERVE_TOKENS);

        assert!(
            !plan_context_budget(&history, &config, PRE_TURN_FLUSH_THRESHOLD).over_hard_limit,
            "the fixture history must fit the window on its own"
        );
        assert!(
            budgeted_tokens(estimate_history_tokens_with_source(&history)).saturating_add(tool_tokens) > usable_window,
            "the fixture schemas must push the complete request over the window"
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
        .expect("the preflight must keep the turn inside the window, not fail it");

        assert_eq!(result, "done");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "one provider round-trip");
        assert!(
            history.len() < original_len,
            "the existing policy must shrink the request before the provider is reached"
        );
        assert!(
            max_request_tokens.load(Ordering::SeqCst)
                <= usable_window.saturating_add(APPENDED_SECTION_JOIN_SLACK_TOKENS),
            "the provider must not be called with a request the window cannot hold: {} tokens against {usable_window}",
            max_request_tokens.load(Ordering::SeqCst)
        );
    })
    .await;
}

/// The control: the same history and the same window, with small schemas,
/// must reach the provider exactly as it did before tool payloads were
/// counted.
#[tokio::test]
async fn small_native_tool_schemas_leave_the_turn_on_the_unchanged_provider_path() {
    configured_small_native_schema_fixture().await;
}

#[tokio::test]
async fn excluded_native_tool_schema_is_not_published_by_a_fallback_answer() {
    small_native_schema_fixture(true).await;
}

// Keep this owned fixture's concrete work out of CleanupScope's select state.
#[inline(never)]
fn boxed_native_schema_work<'a>(
    work: impl std::future::Future<Output = anyhow::Result<()>> + Send + 'a,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
    Box::pin(work)
}

async fn small_native_schema_fixture(excluded: bool) {
    let wide_registry = crate::agent::turn_tests::admission::registry_with_search(vec![Box::new(
        WideSchemaTool::with_fields("file_read", 1),
    )]);
    let wide_specs = business_tool_specs_of(&wide_registry);
    let wide_tool_tokens =
        budgeted_tokens(crate::agent::turn_context::measure_native_tool_payload(&wide_specs).measurement);

    let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(NarrowSchemaTool { name: "file_read" })];
    let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
    let tool_specs = business_tool_specs_of(&tools_registry);
    let tool_tokens = budgeted_tokens(crate::agent::turn_context::measure_native_tool_payload(&tool_specs).measurement);

    let mut history = context_budget_fixture_history(wide_tool_tokens.saturating_mul(4));
    history
        .last_mut()
        .expect("current fixture input")
        .content
        .push_str(" Use file_read on /prx/missing.");
    let original_len = history.len();
    let config = context_budget_fixture_config(&history, wide_tool_tokens / 2);
    let usable_window = config.max_context_tokens.saturating_sub(config.reserve_tokens);
    assert!(
        budgeted_tokens(estimate_history_tokens_with_source(&history)).saturating_add(tool_tokens) <= usable_window,
        "the control schemas must still fit the same window"
    );

    let tmp = TempDir::new().unwrap();
    let cleanup =
        crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new()).unwrap();
    cleanup
        .run(boxed_native_schema_work(async {
            let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
            let mut admission_config = crate::config::Config::default();
            admission_config.workspace_dir = tmp.path().to_path_buf();
            admission_config.agent.compaction = config.clone();
            admission_config.tool_tiering.always_include = vec!["file_read".to_owned()];
            if excluded {
                admission_config
                    .tool_tiering
                    .always_exclude
                    .push("file_read".to_owned());
            }
            admission_config.cost.prices.insert(
                "ollama/prx-local-model".to_owned(),
                crate::config::schema::ModelPricing {
                    input: 1.0,
                    output: 1.0,
                    cache_write: 1.0,
                    cache_read: 1.0,
                },
            );
            assert!(matches!(
                crate::llm::route_decision::usage_cost_resolution(
                    "ollama", "prx-local-model", 1, 0, 0, 0, &admission_config.cost
                ),
                crate::llm::route_decision::UsagePrice::Priced(value) if value > 0.0
            ));
            let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_memory(
                admission_config,
                &history.last().expect("current fixture input").content,
                Arc::clone(&tools_registry),
                Arc::clone(&memory),
            )
            .await;
            let decision = admission.decision();
            if excluded {
                assert!(
                    decision
                        .service
                        .agent_execution_specs(decision.proof, decision.context)
                        .unwrap()
                        .specs
                        .is_empty()
                );
                assert!(decision.context.execution_refs().is_empty());
                assert!(decision.context.is_run());
            } else {
                let diagnostic = format!("{:?}", decision.context.runtime().trusted.budgets);
                eprintln!(
                    "actual_small_native_admission={}",
                    serde_json::to_string(&diagnostic).unwrap()
                );
                admission.assert_core_specs(&tool_specs);
            }
            let runtime = admission.memory_runtime();

            let calls = Arc::new(AtomicUsize::new(0));
            let max_request_tokens = Arc::new(AtomicUsize::new(0));
            let provider = NativeToolProvider::recording("done", &calls, &max_request_tokens);

            let result = run_turn(
                &mut history,
                crate::agent::turn_request::TurnRequest {
                    advice: None,
                    channel_name: "terminal",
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
            .map(|(outcome, _trace)| outcome.into_text());

            if excluded {
                assert_eq!(
                    calls.load(Ordering::SeqCst),
                    1,
                    "a text-only confidence Answer remains permitted"
                );
                assert_eq!(result.expect("fallback Answer uses no excluded schema"), "done");
                return Ok(());
            }
            let result = result.expect("a request that fits must reach the provider untouched");

            assert_eq!(result, "done");
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                history.len(),
                original_len.saturating_add(1),
                "nothing may be compacted away; only the answer is appended"
            );

            // The durable event and the request that left for the provider must
            // report the same total, because both are produced by one estimator.
            let principal = admission.principal();
            let events = memory.list_message_events_since(&principal, 0, 10).await.unwrap();
            let payload: serde_json::Value = serde_json::from_str(
                events
                    .iter()
                    .find(|event| event.event_type == "llm.request.context.compiled")
                    .and_then(|event| event.raw_payload_json.as_deref())
                    .expect("compiled request context payload"),
            )
            .unwrap();
            assert_eq!(
                payload["request_estimate"]["total_tokens"].as_u64(),
                u64::try_from(max_request_tokens.load(Ordering::SeqCst)).ok(),
                "the reported total must be the total that was sent"
            );
            Ok(())
        }))
        .await
        .unwrap();
}

async fn configured_small_native_schema_fixture() {
    use futures::FutureExt;
    let excluded = false;
    let wide_registry = crate::agent::turn_tests::admission::registry_with_search(vec![Box::new(
        WideSchemaTool::with_fields("file_read", 16),
    )]);
    let wide_specs = business_tool_specs_of(&wide_registry);
    let wide_tool_tokens =
        budgeted_tokens(crate::agent::turn_context::measure_native_tool_payload(&wide_specs).measurement);

    let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(WideSchemaTool::with_fields("file_read", 1))];
    let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
    let tool_specs = business_tool_specs_of(&tools_registry);
    let tool_tokens = budgeted_tokens(crate::agent::turn_context::measure_native_tool_payload(&tool_specs).measurement);

    let mut history = context_budget_fixture_history(wide_tool_tokens.saturating_mul(4));
    history
        .last_mut()
        .expect("current fixture input")
        .content
        .push_str(" Use file_read.");
    let original_len = history.len();
    let config = decision_sized_fixture_config(context_budget_fixture_config(&history, wide_tool_tokens / 2));
    let usable_window = config.max_context_tokens.saturating_sub(config.reserve_tokens);
    // Q53: scale the paired schemas and history together, retaining the same
    // headroom formula and response reserve. The real decision slice is capped
    // at 8192 and the loopback plan splits that slice across two possible sends.
    let decision_tokens = (usable_window / 8).min(8192);
    assert_eq!(
        decision_tokens, 8192,
        "scaled fixture must reach the existing decision reservation cap"
    );
    assert_eq!(config.reserve_tokens, CONTEXT_BUDGET_FIXTURE_RESERVE_TOKENS);
    let main_input_limit = usable_window.checked_sub(decision_tokens).expect("main input room");
    let narrow_total = budgeted_tokens(estimate_history_tokens_with_source(&history))
        .saturating_add(tool_tokens)
        .saturating_add(compiled_instruction_tokens(&tool_specs));
    assert!(
        narrow_total <= main_input_limit,
        "scaled small request must fit after the declared decision reservation"
    );
    // Compare both schema controls against the same usable main window after
    // the declared reservation. The inverse fixture sizing preserves that
    // original main window while funding the larger decision slice.
    assert!(
        budgeted_tokens(estimate_history_tokens_with_source(&history)).saturating_add(wide_tool_tokens)
            > main_input_limit,
        "paired wide request must still exceed the same main window"
    );

    assert!(
        budgeted_tokens(estimate_history_tokens_with_source(&history)).saturating_add(tool_tokens) <= usable_window,
        "the control schemas must still fit the same window"
    );

    let workspace = TempDir::new().unwrap().keep();
    eprintln!("owned_native_schema_workspace={}", workspace.display());
    let tmp = workspace.as_path();
    let driver = crate::agent::agent::native_decision_fixture::Driver::start("native_tool")
        .await
        .expect("actual native decision endpoint")
        .retain_evidence_at(workspace.clone());
    let endpoint = driver.endpoint().to_owned();
    driver
        .run_factory(|| async {
            let cleanup =
                crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())
                    .unwrap();
            let work = boxed_native_schema_work(async {
                let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp).unwrap());
                let mut admission_config = crate::config::Config::default();
                admission_config.workspace_dir = tmp.to_path_buf();
                admission_config.agent.compaction = config.clone();
                admission_config.tool_tiering.always_include = vec!["file_read".to_owned()];
                if excluded {
                    admission_config
                        .tool_tiering
                        .always_exclude
                        .push("file_read".to_owned());
                }
                admission_config.cost.prices.insert(
                    "ollama/prx-local-model".to_owned(),
                    crate::config::schema::ModelPricing {
                        input: 1.0,
                        output: 1.0,
                        cache_write: 1.0,
                        cache_read: 1.0,
                    },
                );
                assert!(matches!(
                    crate::llm::route_decision::usage_cost_resolution(
                        "ollama", "prx-local-model", 1, 0, 0, 0, &admission_config.cost
                    ),
                    crate::llm::route_decision::UsagePrice::Priced(value) if value > 0.0
                ));
                let calls = Arc::new(AtomicUsize::new(0));
                let max_request_tokens = Arc::new(AtomicUsize::new(0));
                let provider = NativeToolProvider::recording("done", &calls, &max_request_tokens);
                // This control measures provider payloads, not host scheduling
                // latency. Keep real endpoint I/O and a bounded wall wait while
                // the unchanged decision budget uses the fixture's logical clock.
                let admission = tokio::time::timeout(
                    Duration::from_secs(5),
                    crate::runtime::logical_clock::scope(
                        crate::runtime::logical_clock::ManualClock::new(),
                        crate::agent::turn_tests::admission::AdmittedTurn::configured_native_schema(
                            admission_config,
                            &history.last().expect("test: current fixture input").content,
                            Arc::clone(&tools_registry),
                            Arc::clone(&memory),
                            &endpoint,
                            &provider,
                        ),
                    ),
                )
                .await
                .expect("test: native schema admission must complete real I/O");
                let decision = admission.decision();
                if excluded {
                    assert!(
                        decision
                            .service
                            .agent_execution_specs(decision.proof, decision.context)
                            .is_err()
                    );
                    assert!(!decision.context.is_run());
                } else {
                    let diagnostic = format!("{:?}", decision.context.runtime().trusted.budgets);
                    eprintln!(
                        "actual_small_native_admission={}",
                        serde_json::to_string(&diagnostic).unwrap()
                    );
                    let business_specs: Vec<_> = tool_specs
                        .iter()
                        .filter(|spec| spec.name == "file_read")
                        .cloned()
                        .collect();
                    assert_eq!(business_specs.len(), 1, "one exact file_read business definition");
                    admission.assert_core_specs(&business_specs);
                    assert!(
                        decision
                            .service
                            .agent_capability_search_spec(decision.proof, decision.context)
                            .expect("optional search publication")
                            .is_none(),
                        "this fixture has no discoverable family"
                    );
                    let actual_narrow_total = budgeted_tokens(estimate_history_tokens_with_source(&history))
                        .saturating_add(budgeted_tokens(
                            crate::agent::turn_context::measure_native_tool_payload(&business_specs).measurement,
                        ))
                        .saturating_add(compiled_instruction_tokens(&business_specs));
                    assert!(
                        actual_narrow_total <= main_input_limit,
                        "actual file_read-only request must fit the unchanged main window"
                    );
                }
                let runtime = admission.memory_runtime();

                let result = run_turn(
                    &mut history,
                    crate::agent::turn_request::TurnRequest {
                        advice: None,
                        channel_name: "terminal",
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
                        hooks: &HookManager::new(tmp.to_path_buf()),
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
                .map(|(outcome, _trace)| outcome.into_text());

                let result = result.expect("a request that fits must reach the provider untouched");

                assert_eq!(result, "done");
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                assert_eq!(
                    history.len(),
                    original_len.saturating_add(1),
                    "nothing may be compacted away; only the answer is appended"
                );

                // The durable event and the request that left for the provider must
                // report the same total, because both are produced by one estimator.
                let principal = admission.principal();
                let events = memory.list_message_events_since(&principal, 0, 10).await.unwrap();
                let payload: serde_json::Value = serde_json::from_str(
                    events
                        .iter()
                        .find(|event| event.event_type == "llm.request.context.compiled")
                        .and_then(|event| event.raw_payload_json.as_deref())
                        .expect("compiled request context payload"),
                )
                .unwrap();
                assert_eq!(
                    payload["request_estimate"]["total_tokens"].as_u64(),
                    u64::try_from(max_request_tokens.load(Ordering::SeqCst)).ok(),
                    "the reported total must be the total that was sent"
                );
                let _ = admission.decision().context.terminal_execution_trace();
                Ok(())
            });
            let caught = cleanup
                .run(async { Ok(std::panic::AssertUnwindSafe(work).catch_unwind().await) })
                .await
                .expect("actual native fixture owner and both queues drain");
            match caught {
                Ok(result) => result.unwrap(),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        })
        .await;
    std::fs::remove_dir_all(&workspace).expect("remove successful owned native schema fixture");
}
/// One estimator, two inputs: the preflight measures `history`, the event
/// measures the prepared request. The event carries both totals, so the
/// difference between what the window decision was made on and what
/// actually left is a number an operator can read.
#[tokio::test]
async fn the_compiled_request_event_reports_the_budgeted_and_the_prepared_totals() {
    Box::pin(async {
        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(NarrowSchemaTool { name: "file_read" })];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let tool_specs = business_tool_specs_of(&tools_registry);
        let tool_surface = crate::agent::turn_context::measure_request_tool_surface(true, &tool_specs);
        let native_tokens = budgeted_tokens(tool_surface.native_payload.measurement);
        let instruction_tokens = budgeted_tokens(tool_surface.instructions);
        assert!(
            instruction_tokens > 0,
            "the fixture must publish sections that are appended after the budget"
        );

        let mut history = context_budget_fixture_history(instruction_tokens.saturating_mul(8).max(4096));
        history
            .last_mut()
            .expect("current fixture input")
            .content
            .push_str(" Use file_read.");
        let config = decision_sized_fixture_config(context_budget_fixture_config(
            &history,
            instruction_tokens.saturating_mul(4),
        ));
        let main_compaction = fixture_main_compaction(&config);
        let history_tokens = budgeted_tokens(estimate_history_tokens_with_source(&history));
        assert!(
            !plan_context_budget(&history, &main_compaction, PRE_TURN_FLUSH_THRESHOLD).over_hard_limit,
            "nothing may be trimmed, so the budgeted figures stay comparable with the fixture"
        );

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

        let calls = Arc::new(AtomicUsize::new(0));
        let max_request_tokens = Arc::new(AtomicUsize::new(0));
        let provider = NativeToolProvider::recording("done", &calls, &max_request_tokens);

        let result = run_turn(
            &mut history,
            crate::agent::turn_request::TurnRequest {
                advice: None,
                channel_name: "terminal",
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
        .expect("a request that fits must reach the provider");
        assert_eq!(result, "done");

        let principal = admission.principal();
        let events = memory
            .list_message_events_since(&principal, 0, 10)
            .await
            .expect("test: message events");
        let payload: serde_json::Value = serde_json::from_str(
            events
                .iter()
                .find(|event| event.event_type == "llm.request.context.compiled")
                .and_then(|event| event.raw_payload_json.as_deref())
                .expect("test: compiled request context payload"),
        )
        .expect("test: payload json");
        let estimate = &payload["request_estimate"];

        assert_eq!(
            estimate["budgeted_messages_tokens"].as_u64(),
            u64::try_from(history_tokens).ok(),
            "the budgeted message figure is the history the preflight measured"
        );
        assert_eq!(
            estimate["budgeted_total_tokens"].as_u64(),
            u64::try_from(
                history_tokens
                    .saturating_add(native_tokens)
                    .saturating_add(instruction_tokens)
                    .saturating_add(APPENDED_SECTION_FRAMING_TOKENS)
            )
            .ok(),
            "the budgeted total is that history plus everything the tool surface adds, framing included"
        );
        assert_eq!(
            estimate["instruction_tokens"].as_u64(),
            u64::try_from(instruction_tokens).ok(),
            "the appended sections are reported on their own so the delta is attributable"
        );
        assert_eq!(
            estimate["total_tokens"].as_u64(),
            u64::try_from(max_request_tokens.load(Ordering::SeqCst)).ok(),
            "the prepared total is the total that was sent"
        );
        assert_ne!(
            estimate["total_tokens"].as_u64(),
            estimate["budgeted_messages_tokens"]
                .as_u64()
                .map(|tokens| tokens.saturating_add(u64::try_from(native_tokens).unwrap_or(u64::MAX))),
            "the prepared request carries the appended sections the budgeted message figure does not"
        );
    })
    .await;
}

/// The compiled snapshot appends its prompt sections to the system message
/// after the preflight has run, so a request that fits the window only
/// because those sections were invisible to the budget has to be brought
/// back inside it.
///
/// `gpio_read` is one of the names that make the snapshot render the
/// hardware-access section, so the appended prompt text dominates this
/// fixture's very small native payload: what overruns the window here is
/// prompt, not schema.
#[tokio::test]
async fn context_budget_counts_the_appended_prompt_sections_before_the_provider_call() {
    Box::pin(async {
        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(NarrowSchemaTool { name: "gpio_read" })];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        // The only business capability is direct; no deferred entry remains for
        // capability_search. Measure precisely the schema actually offered.
        let tool_specs = tool_specs_of(&tools_registry)
            .into_iter()
            .filter(|spec| spec.name != "capability_search")
            .collect::<Vec<_>>();
        let appended_tokens = compiled_instruction_tokens(&tool_specs);
        let payload_tokens =
            budgeted_tokens(crate::agent::turn_context::measure_native_tool_payload(&tool_specs).measurement);
        assert!(
            payload_tokens < appended_tokens,
            "the appended sections, not the schemas, must be what overruns this fixture: \
                 {payload_tokens} payload tokens against {appended_tokens} appended tokens"
        );

        let mut history = context_budget_fixture_history(appended_tokens.saturating_mul(8).max(4096));
        history
            .last_mut()
            .expect("current fixture input")
            .content
            .push_str(" Use gpio_read.");
        let oldest_turn = history.get(1).map(|message| message.content.clone());
        assert!(oldest_turn.is_some(), "the fixture must have a message to give up");
        let config = decision_sized_fixture_config(context_budget_fixture_config(&history, appended_tokens));
        let main_compaction = fixture_main_compaction(&config);
        let usable_window = main_compaction
            .max_context_tokens
            .saturating_sub(main_compaction.reserve_tokens);
        assert!(
            !plan_context_budget(&history, &main_compaction, PRE_TURN_FLUSH_THRESHOLD).over_hard_limit,
            "the fixture history must fit the window on its own"
        );

        let calls = Arc::new(AtomicUsize::new(0));
        let max_request_tokens = Arc::new(AtomicUsize::new(0));
        let provider = NativeToolProvider::recording("done", &calls, &max_request_tokens);

        let workspace = TempDir::new().expect("budget fixture workspace");
        let mut admission_config = crate::config::Config::default();
        admission_config.workspace_dir = workspace.path().to_path_buf();
        admission_config.agent.compaction = config.clone();
        admission_config
            .tool_tiering
            .always_include
            .push("gpio_read".to_owned());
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
        .expect("the preflight must keep the turn inside the window, not fail it");

        assert_eq!(result, "done");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "one provider round-trip");
        assert_ne!(
            history.get(1).map(|message| message.content.clone()),
            oldest_turn,
            "the appended prompt sections must be budgeted, so the oldest turn has to give way to them"
        );
        assert!(
            max_request_tokens.load(Ordering::SeqCst)
                <= usable_window.saturating_add(APPENDED_SECTION_JOIN_SLACK_TOKENS),
            "the provider must not be called with a request the window cannot hold: {} tokens against {usable_window}",
            max_request_tokens.load(Ordering::SeqCst)
        );
    })
    .await;
}

/// Room the mid-turn fixtures leave beside the history: enough that the
/// first iteration fits the reserved window with nothing to spare, and far
/// less than one tool round adds, so only the round can push the turn over.
const MID_TURN_SATURATED_SLACK_TOKENS: usize = 8;

/// A window that holds exactly this history plus `slack_tokens` once the
/// published tool surface has taken its share of it.
///
/// Summary compaction is off: it would leave a marker in history and change
/// what the next request is made of, and these fixtures are about the trim.
fn mid_turn_floor_fixture_config(
    history: &[ChatMessage],
    tool_surface: crate::agent::turn_context::RequestToolMeasurement,
    slack_tokens: usize,
) -> crate::config::AgentCompactionConfig {
    crate::config::AgentCompactionConfig {
        mode: crate::config::AgentCompactionMode::Off,
        reserve_tokens: CONTEXT_BUDGET_FIXTURE_RESERVE_TOKENS,
        keep_recent_messages: 2,
        max_context_tokens: budgeted_tokens(estimate_history_tokens_with_source(history))
            .saturating_add(slack_tokens)
            .saturating_add(budgeted_request_tool_tokens(tool_surface))
            .saturating_add(CONTEXT_BUDGET_FIXTURE_RESERVE_TOKENS),
        max_context_tokens_explicit: true,
        ..crate::config::AgentCompactionConfig::default()
    }
}

/// Premise for the saturated mid-turn fixtures: freeing the older exchange
/// alone could not have satisfied the trim, so it had to reach the
/// question.
///
/// The older exchange's absence proves only that *a* trim ran. If the
/// fixture's arithmetic drifted so the trim stopped right after that
/// exchange, the question would never have been removed, and the
/// "restored exactly once" assertions would pass while proving nothing
/// about the floor (R-B6i R3). So the history the trim faced, minus the
/// older exchange, must still exceed the limit the mid-turn trim enforces.
/// It is rebuilt from the second request with the fixture's own system
/// prompt, because the served system message also carries the rendered
/// tool instructions the reserved window already accounts for.
fn assert_the_trim_had_to_reach_the_question(second: &[ChatMessage], reserved: &crate::config::AgentCompactionConfig) {
    let without_the_older_exchange: Vec<ChatMessage> =
        std::iter::once(ChatMessage::system("stable base system prompt"))
            .chain(second.iter().filter(|message| message.role != "system").cloned())
            .collect();
    let tokens = estimate_history_tokens(&without_the_older_exchange);
    let limit = reserved.max_context_tokens.saturating_sub(reserved.reserve_tokens);
    assert!(
        tokens > limit,
        "premise: the history minus the older exchange ({tokens} tokens) must still exceed the \
             mid-turn limit ({limit}), or the trim stopped before the question and this fixture \
             proves nothing about the floor"
    );
}

/// Records the exact message list of every request it is asked to serve and
/// answers from a script. The capability flag picks the tool dialect, so one
/// fixture covers the native and the prompt-guided path.
struct RequestRecordingProvider {
    native_tools: bool,
    responses: Arc<Mutex<VecDeque<ChatResponse>>>,
    requests: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
}

impl RequestRecordingProvider {
    fn new(native_tools: bool, responses: Vec<ChatResponse>) -> Self {
        Self {
            native_tools,
            responses: Arc::new(Mutex::new(responses.into())),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<Vec<ChatMessage>> {
        self.requests.lock().expect("test: request log lock").clone()
    }
}

#[async_trait]
impl Provider for RequestRecordingProvider {
    fn capabilities(&self) -> crate::providers::traits::ProviderCapabilities {
        crate::providers::traits::ProviderCapabilities {
            native_tool_calling: self.native_tools,
            vision: false,
        }
    }

    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        anyhow::bail!("test: chat_with_system is not on the tool-loop path these fixtures drive")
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

/// One prompt-guided tool call, in the tag form `parse_tool_calls` reads.
fn prompt_guided_tool_call_response(tool: &str) -> ChatResponse {
    ChatResponse {
        text: Some(format!(
            "<tool_call>\n{{\"name\":\"{tool}\",\"arguments\":{{}}}}\n</tool_call>"
        )),
        tool_calls: Vec::new(),
        reasoning_content: None,
    }
}

fn scripted_text_response(text: &str) -> ChatResponse {
    ChatResponse {
        text: Some(text.to_string()),
        tool_calls: Vec::new(),
        reasoning_content: None,
    }
}

#[path = "engine_budget_trim_after_tools.rs"]
mod trim_after_tools;

#[path = "engine_budget_trim_only_preflight.rs"]
mod trim_only_preflight;
