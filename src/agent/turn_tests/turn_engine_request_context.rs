use super::*;

/// Lower bound on the serialized size of one fixture tool, in bytes.
const WIDE_SCHEMA_TOOL_DESCRIPTION_CHARS: usize = 4_000;

/// USERINFO-2: the loop names its provider in the request-context event
/// payload, as the `<provider>/<model>` recipient of that event, and in
/// every hook payload. A `custom:` URL may carry `user:password@`; none of
/// these durable or outbound records may carry it.
#[tokio::test]
async fn a_loop_turn_records_its_provider_without_url_userinfo() {
    let tmp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
    let mut history = vec![ChatMessage::system("system"), ChatMessage::user("hello")];

    let mut config = crate::config::Config::default();
    config.workspace_dir = tmp.path().to_path_buf();
    config.cost.prices.insert(
        "custom:http://u:SECRET-fixture-pw@127.0.0.1:1/v1/mock-model".to_owned(),
        crate::config::schema::ModelPricing {
            input: 1.0,
            output: 1.0,
            cache_write: 1.0,
            cache_read: 1.0,
        },
    );
    let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_model(
        config,
        &history.last().expect("source input").content,
        Arc::new(Vec::new()),
        Arc::clone(&memory),
        ("custom:http://u:SECRET-fixture-pw@127.0.0.1:1/v1", "mock-model"),
    )
    .await;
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
                read_only_tool_concurrency_window: 1,
                priority_scheduling_enabled: false,
                low_priority_tool_names: Vec::new(),
            },
            compaction: None,
            decision: admission.decision(),
        },
        crate::agent::turn_request::TurnServices {
            provider: &ScriptedProvider::from_text_responses(vec!["done"]),
            provider_name: "custom:http://u:SECRET-fixture-pw@127.0.0.1:1/v1",
            model: "mock-model",
            temperature: 0.0,
            tools_registry: Arc::new(Vec::new()),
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
    .unwrap();
    assert_eq!(result, "done");

    let principal = admission.principal();
    let events = memory.list_message_events_since(&principal, 0, 20).await.unwrap();
    let event = events
        .iter()
        .find(|event| event.event_type == "llm.request.context.compiled")
        .expect("compiled request context event");
    assert_eq!(
        event.recipient.as_deref(),
        Some("custom:http://[redacted]@127.0.0.1:1/v1/mock-model")
    );
    let stored = format!("{events:?}");
    assert!(
        !stored.contains("SECRET-fixture-pw"),
        "a loop event kept the password: {stored}"
    );
}

#[tokio::test]
async fn compiled_request_context_is_persisted_with_transcript_lineage_without_prompt_content() {
    // Q52: evidence prerequisite only; preserve sensitive prompt exclusion and source lineage.
    Box::pin(async {
        let tmp = TempDir::new().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let mut history = vec![
            ChatMessage::system("private system instructions"),
            ChatMessage::user("hello"),
        ];

        let tools_registry = Arc::new(Vec::new());
        let mut config = crate::config::Config::default();
        config.workspace_dir = tmp.path().to_path_buf();
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_memory(
            config,
            &history.last().expect("source input").content,
            Arc::clone(&tools_registry),
            Arc::clone(&memory),
        )
        .await;
        admission.assert_selected_specs(&[]);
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
                    read_only_tool_concurrency_window: 1,
                    priority_scheduling_enabled: false,
                    low_priority_tool_names: Vec::new(),
                },
                compaction: None,
                decision: admission.decision(),
            },
            crate::agent::turn_request::TurnServices {
                provider: &ScriptedProvider::from_text_responses(vec!["done"]),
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
        .unwrap();
        assert_eq!(result, "done");

        let principal = admission.principal();
        let events = memory.list_message_events_since(&principal, 0, 10).await.unwrap();
        let event = events
            .iter()
            .find(|event| event.event_type == "llm.request.context.compiled")
            .expect("compiled request context event");
        let source = events
            .iter()
            .find(|event| event.role == "user" && event.event_type == "message.created")
            .expect("durable original user event");
        assert!(source.id > 0);
        assert_eq!(event.workspace_id, source.workspace_id);
        assert_eq!(event.owner_id, source.owner_id);
        assert_eq!(event.session_key, source.session_key);
        assert_eq!(event.run_id, source.run_id);
        assert_eq!(event.causation_event_id.as_deref(), Some(source.event_id.as_str()));
        let payload: serde_json::Value =
            serde_json::from_str(event.raw_payload_json.as_deref().expect("request context payload")).unwrap();
        assert_eq!(payload["schema_version"], 1);
        assert_eq!(payload["iteration"], 1);
        assert_eq!(payload["tool_snapshot"]["count"], 0);
        assert_eq!(payload["system_prompt"]["sha256"].as_str().map(str::len), Some(64));
        assert!(
            !event
                .raw_payload_json
                .as_deref()
                .unwrap_or_default()
                .contains("private system instructions"),
            "durable provenance must not duplicate system prompt content"
        );
    })
    .await;
}

/// Native tool schemas are part of the request the provider receives, so the
/// durable request event has to account for their size next to the prompt's.
/// Sizes, counts and estimates only: the event must never carry a schema
/// body, a prompt body or a tool argument.
#[tokio::test]
async fn compiled_request_event_accounts_for_prompt_and_tool_payload_sizes() {
    Box::pin(async {
        // Q45: Compiled-request telemetry accounts for real prompt and schema sizes.
        Box::pin(async {
            let tmp = TempDir::new().unwrap();
            let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
            let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(WideSchemaTool::new("wide_schema_probe"))];
            let mut history = vec![
                ChatMessage::system("compact system instructions"),
                ChatMessage::user("Use wide_schema_probe."),
            ];

            let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
            let mut config = crate::config::Config::default();
            config.workspace_dir = tmp.path().to_path_buf();
            // Prediction-free opening (R9, R28): the fixture tool is configured Direct.
            config.tool_tiering.always_include.push("wide_schema_probe".to_owned());
            config.decision_engine.enabled = true;
            config.decision_engine.backend.get_or_insert_with(Default::default).kind =
                crate::config::schema::decision_engine::BackendSelection::Fixed(
                    crate::config::schema::decision_engine::BackendKind::Builtin,
                );
            let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_memory(
                config,
                &history.last().expect("source input").content,
                Arc::clone(&tools_registry),
                Arc::clone(&memory),
            )
            .await;
            // Every registered business tool is configured Direct, so nothing is
            // left to search and the turn carries no search control.
            let expected_specs = business_tool_specs_of(&tools_registry);
            admission.assert_core_specs(&expected_specs);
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
                        read_only_tool_concurrency_window: 1,
                        priority_scheduling_enabled: false,
                        low_priority_tool_names: Vec::new(),
                    },
                    compaction: None,
                    decision: admission.decision(),
                },
                crate::agent::turn_request::TurnServices {
                    provider: &NativeToolProvider::returning("done"),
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
            .unwrap();
            assert_eq!(result, "done");

            let principal = admission.principal();
            let events = memory.list_message_events_since(&principal, 0, 10).await.unwrap();
            let event = events
                .iter()
                .find(|event| event.event_type == "llm.request.context.compiled")
                .expect("compiled request context event");
            let raw = event.raw_payload_json.as_deref().expect("request context payload");
            let payload: serde_json::Value = serde_json::from_str(raw).unwrap();

            // The one Direct business schema is the whole surface (no search
            // control: nothing is left to search), and it must be measured.
            assert_eq!(payload["tool_snapshot"]["count"], expected_specs.len());
            assert_eq!(payload["tool_snapshot"]["sha256"].as_str().map(str::len), Some(64));

            let estimate = &payload["request_estimate"];
            let messages_bytes = estimate["messages_bytes"].as_u64().expect("messages byte count");
            let messages_chars = estimate["messages_chars"].as_u64().expect("messages char count");
            let messages_tokens = estimate["messages_tokens"].as_u64().expect("messages token estimate");
            let tool_bytes = estimate["native_tool_bytes"].as_u64().expect("native tool byte count");
            let tool_tokens = estimate["native_tool_tokens"]
                .as_u64()
                .expect("native tool token estimate");
            let total_tokens = estimate["total_tokens"].as_u64().expect("total request token estimate");

            assert!(messages_bytes > 0, "the prompt must be measured");
            assert!(messages_chars > 0, "the prompt must be measured in characters too");
            assert!(
                messages_tokens > 0,
                "the prompt token estimate must be deterministic and non-zero"
            );
            assert!(
                tool_bytes > u64::try_from(WIDE_SCHEMA_TOOL_DESCRIPTION_CHARS).unwrap_or(u64::MAX),
                "the serialized native tool payload must cover the whole schema, got {tool_bytes} bytes"
            );
            assert!(tool_tokens > 0, "the native tool payload must carry a token estimate");
            assert_eq!(
                total_tokens,
                messages_tokens.saturating_add(tool_tokens),
                "the reported total must be the prompt estimate plus the tool payload estimate"
            );
            assert_eq!(
                estimate["token_source"].as_str(),
                Some("cl100k_proxy"),
                "the event must name the estimator it used"
            );

            assert!(
                !raw.contains(WIDE_SCHEMA_TOOL_BODY_MARKER),
                "durable provenance must not duplicate tool schema bodies"
            );
            assert!(
                !raw.contains("compact system instructions"),
                "durable provenance must not duplicate system prompt content"
            );
        })
        .await;
    })
    .await;
}

/// Number of alias specs the MCP fixture publishes beside its root.
const MCP_ALIAS_FIXTURE_ALIASES: usize = 3;

/// An `mcp_call` root that publishes itself plus a fixed set of aliases,
/// the way a live MCP router does after discovery.
struct McpAliasFixtureTool;

#[async_trait]
impl Tool for McpAliasFixtureTool {
    fn name(&self) -> &str {
        "mcp_call"
    }

    fn description(&self) -> &str {
        "mcp router"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    fn specs(&self) -> Vec<crate::tools::ToolSpec> {
        let mut specs = vec![self.spec()];
        specs.extend((0..MCP_ALIAS_FIXTURE_ALIASES).map(|index| crate::tools::ToolSpec {
            name: format!("mcp__fixture__alias_{index}"),
            description: "alias".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }));
        specs
    }

    fn supports_name(&self, name: &str) -> bool {
        name == "mcp_call" || name.starts_with("mcp__fixture__")
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<crate::tools::ToolResult> {
        Ok(crate::tools::ToolResult {
            success: true,
            output: "ok".to_string(),
            error: None,
        })
    }
}

/// The compiled-request event splits the published tool surface into the
/// registry roots, the routed roots and the specs each adapter family
/// published (SPLASH-F4 R2).
///
/// One root may publish many specs. After real discovery admission, the
/// two business roots and search control publish their definitions plus
/// the MCP aliases. The event must distinguish roots from alias schemas.
#[tokio::test]
async fn compiled_request_event_breaks_the_tool_surface_down_by_root_and_adapter() {
    let tmp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
    let tools_registry: Vec<Box<dyn Tool>> = vec![
        Box::new(NarrowSchemaTool { name: "plain_probe" }),
        Box::new(McpAliasFixtureTool),
    ];
    let mut history = vec![ChatMessage::system("sys"), ChatMessage::user("Use plain_probe.")];

    let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
    let mut config = crate::config::Config::default();
    config.workspace_dir = tmp.path().to_path_buf();
    // Prediction-free opening (R9, R28): the fixture tool is configured Direct.
    config.tool_tiering.always_include.push("plain_probe".to_owned());
    // A default install publishes every tool; discovery needs the deferred surface.
    config.tool_tiering.defer_unlisted = Some(true);
    let discovered = std::iter::once("mcp_call".to_owned())
        .chain((0..MCP_ALIAS_FIXTURE_ALIASES).map(|index| format!("mcp__fixture__alias_{index}")))
        .collect::<Vec<_>>();
    let final_rounds = vec![ChatResponse {
        text: Some("done".to_owned()),
        tool_calls: Vec::new(),
        reasoning_content: None,
    }];
    let mut rounds = vec![
        ChatResponse {
            text: None,
            tool_calls: discovered
                .iter()
                .enumerate()
                .map(|(index, name)| ToolCall {
                    id: format!("search-{index}"),
                    name: "capability_search".to_owned(),
                    arguments: serde_json::json!({"query": name, "limit": 1}).to_string(),
                })
                .collect(),
            reasoning_content: None,
        },
        ChatResponse {
            text: None,
            tool_calls: discovered
                .iter()
                .enumerate()
                .map(|(index, name)| ToolCall {
                    id: format!("append-{index}"),
                    name: name.clone(),
                    arguments: "{}".to_owned(),
                })
                .collect(),
            reasoning_content: None,
        },
    ];
    rounds.extend(final_rounds);
    let provider = NativeScriptedProvider::new(rounds);
    // All targeted fixture tools use native adapters with no filesystem/memory category.
    // Driver validates an actual use_tool/native_tool candidate in the compiled request.
    let driver = crate::agent::agent::native_decision_fixture::Driver::start("native_tool")
        .await
        .expect("owned mechanics decision listener");
    let endpoint = driver.endpoint().to_owned();
    driver
        .run_factory(|| async {
            use futures::FutureExt as _;
            let cleanup =
                crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())
                    .expect("mechanics cleanup owner");
            let mut original_panic = None;
            let drained = cleanup
                .run(q79_boxed_fixture_work(async {
                    let caught = std::panic::AssertUnwindSafe(q79_boxed_fixture_work(async {
                        let admission = crate::agent::turn_tests::admission::AdmittedTurn::configured_native_mechanics(
                            config,
                            &history.last().expect("source input").content,
                            Arc::clone(&tools_registry),
                            Arc::clone(&memory),
                            &endpoint,
                            &provider,
                        )
                        .await;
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
                                    read_only_tool_concurrency_window: 1,
                                    priority_scheduling_enabled: false,
                                    low_priority_tool_names: Vec::new(),
                                },
                                compaction: None,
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
                        .unwrap();
                        assert_eq!(result, "done");

                        let principal = admission.principal();
                        let events = memory.list_message_events_since(&principal, 0, 256).await.unwrap();
                        let event = events
                            .iter()
                            .rev()
                            .find(|event| event.event_type == "llm.request.context.compiled")
                            .expect("compiled request context event");
                        let payload: serde_json::Value =
                            serde_json::from_str(event.raw_payload_json.as_deref().expect("request context payload"))
                                .unwrap();

                        assert_eq!(payload["iteration"], 3, "measure the actual appended surface");
                        let alias_count = u64::try_from(MCP_ALIAS_FIXTURE_ALIASES).unwrap();
                        assert_eq!(payload["tool_snapshot"]["count"], 3 + alias_count);
                        let surface = &payload["tool_surface"];
                        assert_eq!(surface["registry_roots"], 3, "{surface}");
                        assert_eq!(surface["routed_roots"], 3, "{surface}");
                        assert_eq!(surface["published_specs"], 3 + alias_count, "{surface}");
                        assert_eq!(surface["by_adapter"]["native"], 3, "{surface}");
                        assert_eq!(surface["by_adapter"]["mcp_alias"], alias_count, "{surface}");
                        assert_eq!(surface["by_adapter"]["skill"], 0, "{surface}");
                        assert_eq!(surface["by_adapter"]["wasm"], 0, "{surface}");
                        let published = surface["published_specs"].as_u64().expect("published spec count");
                        let routed = surface["routed_roots"].as_u64().expect("routed root count");
                        assert_eq!(
                            published - routed,
                            surface["by_adapter"]["mcp_alias"].as_u64().expect("alias count"),
                            "with one alias-publishing root, the specs beyond the roots are exactly its aliases"
                        );
                    }))
                    .catch_unwind()
                    .await;
                    if let Err(panic) = caught {
                        original_panic = Some(panic);
                    }
                    Ok(())
                }))
                .await;
            if let Some(panic) = original_panic {
                std::panic::resume_unwind(panic);
            }
            drained.expect("mechanics services must drain");
        })
        .await;
}

#[tokio::test]
async fn a_capability_search_hit_is_declared_on_the_next_request_and_not_the_current_one() {
    let tmp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
    let tools_registry: Vec<Box<dyn Tool>> = vec![
        Box::new(NarrowSchemaTool { name: "plain_probe" }),
        Box::new(McpAliasFixtureTool),
    ];
    let mut history = vec![ChatMessage::system("sys"), ChatMessage::user("Use plain_probe.")];

    let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
    let mut config = crate::config::Config::default();
    config.workspace_dir = tmp.path().to_path_buf();
    // Prediction-free opening (R9, R28): the fixture tool is configured Direct.
    config.tool_tiering.always_include.push("plain_probe".to_owned());
    // A default install publishes every tool; discovery needs the deferred surface.
    config.tool_tiering.defer_unlisted = Some(true);
    let rounds = vec![
        ChatResponse {
            text: None,
            tool_calls: vec![ToolCall {
                id: "search-0".to_owned(),
                name: "capability_search".to_owned(),
                arguments: serde_json::json!({"query": "mcp_call", "limit": 1}).to_string(),
            }],
            reasoning_content: None,
        },
        ChatResponse {
            text: Some("done".to_owned()),
            tool_calls: Vec::new(),
            reasoning_content: None,
        },
    ];
    let provider = NativeScriptedProvider::new(rounds);
    // All targeted fixture tools use native adapters with no filesystem/memory category.
    // Driver validates an actual use_tool/native_tool candidate in the compiled request.
    let driver = crate::agent::agent::native_decision_fixture::Driver::start("native_tool")
        .await
        .expect("owned mechanics decision listener");
    let endpoint = driver.endpoint().to_owned();
    driver
        .run_factory(|| async {
            use futures::FutureExt as _;
            let cleanup =
                crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())
                    .expect("mechanics cleanup owner");
            let mut original_panic = None;
            let drained = cleanup
                .run(q79_boxed_fixture_work(async {
                    let caught = std::panic::AssertUnwindSafe(q79_boxed_fixture_work(async {
                        let admission = crate::agent::turn_tests::admission::AdmittedTurn::configured_native_mechanics(
                            config,
                            &history.last().expect("source input").content,
                            Arc::clone(&tools_registry),
                            Arc::clone(&memory),
                            &endpoint,
                            &provider,
                        )
                        .await;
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
                                    read_only_tool_concurrency_window: 1,
                                    priority_scheduling_enabled: false,
                                    low_priority_tool_names: Vec::new(),
                                },
                                compaction: None,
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
                        .unwrap();
                        assert_eq!(result, "done");

                        let principal = admission.principal();
                        let events = memory.list_message_events_since(&principal, 0, 256).await.unwrap();
                        let mut payloads = events
                            .iter()
                            .filter(|event| event.event_type == "llm.request.context.compiled")
                            .filter_map(|event| event.raw_payload_json.as_deref())
                            .filter_map(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                            .collect::<Vec<_>>();
                        payloads.sort_by_key(|payload| payload["iteration"].as_u64().unwrap_or_default());
                        assert_eq!(payloads.len(), 2, "the search request and the next request");
                        let tool_names = |payload: &serde_json::Value| {
                            payload["tool_snapshot"]["tools"]
                                .as_array()
                                .expect("test: fingerprinted tool list")
                                .iter()
                                .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
                                .collect::<Vec<_>>()
                        };
                        // The request that carried the search is not rewritten.
                        assert_eq!(payloads[0]["tool_snapshot"]["count"], 2);
                        assert!(!tool_names(&payloads[0]).iter().any(|name| name == "mcp_call"));
                        // The hit passed the same admission and is declared next.
                        assert_eq!(payloads[1]["tool_snapshot"]["count"], 3);
                        assert!(tool_names(&payloads[1]).iter().any(|name| name == "mcp_call"));
                        assert_ne!(
                            payloads[0]["tool_snapshot"]["sha256"], payloads[1]["tool_snapshot"]["sha256"],
                            "the declared tool set changed, so the snapshot fingerprint must change"
                        );
                    }))
                    .catch_unwind()
                    .await;
                    if let Err(panic) = caught {
                        original_panic = Some(panic);
                    }
                    Ok(())
                }))
                .await;
            if let Some(panic) = original_panic {
                std::panic::resume_unwind(panic);
            }
            drained.expect("mechanics services must drain");
        })
        .await;
}

/// The compiled tool snapshot is rebuilt on every iteration so dynamic
/// backends cannot go stale, but rendering and fingerprinting it is
/// memoized for the turn. After discovery establishes the appended set,
/// two consecutive stable iterations must share the render and system prefix
/// used by provider-side prompt caches.
#[tokio::test]
async fn compiled_tool_snapshot_is_rendered_once_per_turn_with_a_stable_system_prefix() {
    let tmp = TempDir::new().unwrap();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
    let final_rounds = vec![
        ChatResponse {
            text: None,
            tool_calls: vec![ToolCall {
                id: "call-1".to_string(),
                name: "delay_progress".to_string(),
                arguments: "{}".to_string(),
            }],
            reasoning_content: None,
        },
        ChatResponse {
            text: Some("done".to_string()),
            tool_calls: Vec::new(),
            reasoning_content: None,
        },
    ];
    // Four tools registered out of name order: past the point where a
    // registry that happens to be sorted would hide an ordering bug.
    let tools_registry: Vec<Box<dyn Tool>> = vec![
        Box::new(SteadyTool {
            delay: Duration::from_millis(0),
            executions: Arc::new(AtomicUsize::new(0)),
        }),
        Box::new(RefreshCountingTool {
            name: "mcp_probe",
            category: ToolCategory::System,
            refreshes: Arc::new(AtomicUsize::new(0)),
        }),
        Box::new(RefreshCountingTool {
            name: "automation_probe",
            category: ToolCategory::Automation,
            refreshes: Arc::new(AtomicUsize::new(0)),
        }),
        Box::new(RefreshCountingTool {
            name: "extra_probe",
            category: ToolCategory::System,
            refreshes: Arc::new(AtomicUsize::new(0)),
        }),
    ];
    let mut history = vec![
        ChatMessage::system("stable base system prompt"),
        ChatMessage::user("Use delay_progress."),
    ];

    let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
    let mut config = crate::config::Config::default();
    config.workspace_dir = tmp.path().to_path_buf();
    // Prediction-free opening (R9, R28): the fixture tool is configured Direct.
    config.tool_tiering.always_include.push("delay_progress".to_owned());
    // A default install publishes every tool; discovery needs the deferred surface.
    config.tool_tiering.defer_unlisted = Some(true);
    let discovered = ["mcp_probe", "automation_probe", "extra_probe"]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut rounds = vec![
        ChatResponse {
            text: None,
            tool_calls: discovered
                .iter()
                .enumerate()
                .map(|(index, name)| ToolCall {
                    id: format!("search-{index}"),
                    name: "capability_search".to_owned(),
                    arguments: serde_json::json!({"query": name, "limit": 1}).to_string(),
                })
                .collect(),
            reasoning_content: None,
        },
        ChatResponse {
            text: None,
            tool_calls: discovered
                .iter()
                .enumerate()
                .map(|(index, name)| ToolCall {
                    id: format!("append-{index}"),
                    name: name.clone(),
                    arguments: "{}".to_owned(),
                })
                .collect(),
            reasoning_content: None,
        },
    ];
    rounds.extend(final_rounds);
    let provider = NativeScriptedProvider::new(rounds);
    // All targeted fixture tools use native adapters with no filesystem/memory category.
    // Driver validates an actual use_tool/native_tool candidate in the compiled request.
    let driver = crate::agent::agent::native_decision_fixture::Driver::start("native_tool")
        .await
        .expect("owned mechanics decision listener");
    let endpoint = driver.endpoint().to_owned();
    driver
        .run_factory(|| async {
            use futures::FutureExt as _;
            let cleanup =
                crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())
                    .expect("mechanics cleanup owner");
            let mut original_panic = None;
            let drained = cleanup
                .run(q79_boxed_fixture_work(async {
                    let caught = std::panic::AssertUnwindSafe(q79_boxed_fixture_work(async {
                        let admission = crate::agent::turn_tests::admission::AdmittedTurn::configured_mechanics(
                            config,
                            &history.last().expect("source input").content,
                            Arc::clone(&tools_registry),
                            Arc::clone(&memory),
                            &endpoint,
                            &provider,
                        )
                        .await;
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
                                compaction: None,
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
                        .expect("discovery followed by two stable iterations should complete");
                        assert_eq!(result, "done");

                        let principal = admission.principal();
                        let events = memory.list_message_events_since(&principal, 0, 256).await.unwrap();
                        let mut payloads = events
                            .iter()
                            .filter(|event| event.event_type == "llm.request.context.compiled")
                            .filter_map(|event| event.raw_payload_json.as_deref())
                            .filter_map(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                            .collect::<Vec<_>>();
                        payloads.sort_by_key(|payload| payload["iteration"].as_u64().unwrap_or_default());
                        assert_eq!(payloads.len(), 4, "search, append and two stable iterations");
                        let payloads = &payloads[2..];
                        assert_eq!(payloads[0]["iteration"], 3);
                        assert_eq!(payloads[1]["iteration"], 4);

                        assert_eq!(payloads[0]["tool_snapshot"]["count"], 5);
                        assert_eq!(
                            payloads[0]["tool_snapshot"]["sha256"], payloads[1]["tool_snapshot"]["sha256"],
                            "an unchanged tool set must fingerprint identically across iterations"
                        );
                        assert_eq!(
                            payloads[0]["system_prompt"]["sha256"], payloads[1]["system_prompt"]["sha256"],
                            "the system prefix must stay byte-identical across iterations of one turn"
                        );
                        assert_eq!(payloads[0]["tool_snapshot_render"]["hits"], 1);
                        assert_eq!(payloads[0]["tool_snapshot_render"]["misses"], 2);
                        assert_eq!(
                            payloads[1]["tool_snapshot_render"]["hits"], 2,
                            "iteration 4 must reuse iteration 3's rendered snapshot"
                        );
                        assert_eq!(
                            payloads[1]["tool_snapshot_render"]["misses"], 2,
                            "iteration 4 must not re-render or re-fingerprint the snapshot"
                        );

                        let names = payloads[0]["tool_snapshot"]["tools"]
                            .as_array()
                            .expect("test: fingerprinted tool list")
                            .iter()
                            .filter_map(|tool| tool["name"].as_str())
                            .collect::<Vec<_>>();
                        assert_eq!(
                            names,
                            vec![
                                "capability_search",
                                "delay_progress",
                                "automation_probe",
                                "extra_probe",
                                "mcp_probe"
                            ],
                            "the sorted core stays first; discovered entries are sorted within the appended segment",
                        );
                    }))
                    .catch_unwind()
                    .await;
                    if let Err(panic) = caught {
                        original_panic = Some(panic);
                    }
                    Ok(())
                }))
                .await;
            if let Some(panic) = original_panic {
                std::panic::resume_unwind(panic);
            }
            drained.expect("mechanics services must drain");
        })
        .await;
}

#[tokio::test]
async fn image_turn_is_gated_by_catalog_vision_input_before_provider_transport() {
    let calls = Arc::new(AtomicUsize::new(0));
    let provider = VisionProvider {
        calls: Arc::clone(&calls),
        expected_user_text: None,
    };

    let mut history = vec![ChatMessage::user(
        "please inspect [IMAGE:data:image/png;base64,iVBORw0KGgo=]".to_string(),
    )];
    let tools_registry: Vec<Box<dyn Tool>> = Vec::new();
    let observer = NoopObserver;

    let workspace = TempDir::new().expect("multimodal fixture workspace");
    let mut config = crate::config::Config::default();
    config.workspace_dir = workspace.path().to_path_buf();
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(workspace.path()).expect("multimodal fixture memory"));
    let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_model(
        config,
        &history.last().expect("source input").content,
        Arc::new(Vec::new()),
        memory,
        ("ollama", "codellama"),
    )
    .await;
    let err = run_turn(
        &mut history,
        crate::agent::turn_request::TurnRequest {
            advice: None,
            channel_name: "cli",
            scope: None,
            // no document ingest
            mode: ChatMode::default(),
            silent: true,
            expose_stay_silent: false,
            multimodal: &crate::config::MultimodalConfig::default(),
            schedule: crate::agent::turn_request::TurnSchedule {
                read_only_tool_concurrency_window: 2,
                priority_scheduling_enabled: false,
                low_priority_tool_names: Vec::new(),
            },
            compaction: None,
            decision: admission.decision(),
        },
        crate::agent::turn_request::TurnServices {
            provider: &provider,
            provider_name: "ollama",
            model: "codellama",
            temperature: 0.0,
            tools_registry: Arc::new(tools_registry),
            observer: &observer,
            hooks: &crate::hooks::HookManager::new(workspace.path().to_path_buf()),
            approval: None,
            approval_resolver: None,
            runtime_adapter: Some(admission.adapter()),
            // no tool tiering
            memory: ToolLoopMemory::none(),
        },
        crate::agent::turn_request::TurnDelivery {
            cancellation: None,
            on_delta: None,
            // no scope context
            on_tool_call: None,
        },
    )
    .await
    .map(|(outcome, _trace)| outcome.into_text())
    .expect_err("catalog model without vision support should fail");

    assert!(err.to_string().contains("provider_capability_error"), "{err:#}");
    assert!(err.to_string().contains("capability=vision"), "{err:#}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
