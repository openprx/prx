use super::*;

struct NonVisionProvider {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Provider for NonVisionProvider {
    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok("ok".to_string())
    }
}

/// R-C2BU F-5: the vision refusal names the provider; a `custom:` URL may
/// carry `user:password@`, and the channel logs this error verbatim.
#[tokio::test]
async fn the_vision_refusal_names_the_provider_without_url_userinfo() {
    let tmp = TempDir::new().expect("provider redaction workspace");
    let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).expect("redaction memory"));
    let provider = NonVisionProvider {
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let mut history = vec![ChatMessage::user(
        "please inspect [IMAGE:data:image/png;base64,iVBORw0KGgo=]".to_string(),
    )];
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
    let err = run_turn(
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
            provider_name: "custom:http://u:SECRET-fixture-pw@127.0.0.1:1/v1",
            model: "mock-model",
            temperature: 0.0,
            tools_registry: Arc::new(Vec::<Box<dyn Tool>>::new()),
            observer: &NoopObserver,
            hooks: &crate::hooks::HookManager::new(tmp.path().to_path_buf()),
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
    .expect_err("provider without vision support should fail");
    let rendered = format!("{err:#} {err:?}");
    assert!(rendered.contains("capability=vision"), "{rendered}");
    assert!(!rendered.contains("SECRET-fixture-pw"), "{rendered}");
}

#[tokio::test]
async fn run_tool_call_loop_rejects_oversized_image_payload() {
    let calls = Arc::new(AtomicUsize::new(0));
    let provider = VisionProvider {
        calls: Arc::clone(&calls),
        expected_user_text: None,
    };

    let oversized_payload = STANDARD.encode(vec![0_u8; (1024 * 1024) + 1]);
    let mut history = vec![ChatMessage::user(format!(
        "[IMAGE:data:image/png;base64,{oversized_payload}]"
    ))];

    let tools_registry: Vec<Box<dyn Tool>> = Vec::new();
    let observer = NoopObserver;
    let multimodal = crate::config::MultimodalConfig {
        max_images: Some(4),
        max_image_size_mb: Some(1),
        allow_remote_fetch: false,
    };

    let workspace = TempDir::new().expect("multimodal fixture workspace");
    let admission = crate::agent::turn_tests::admission::AdmittedTurn::empty(
        workspace.path(),
        &history.last().expect("source input").content,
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
            multimodal: &multimodal,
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
    .expect_err("oversized payload must fail");

    assert!(
        err.to_string().contains("multimodal image size limit exceeded"),
        "unexpected oversized image refusal: {err:#}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn run_tool_call_loop_accepts_valid_multimodal_request_flow() {
    // Q45: Valid image payload reaches the original vision provider once.
    q79_boxed_fixture_work(Box::pin(q79_boxed_fixture_work(async {
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = VisionProvider {
            calls: Arc::clone(&calls),
            expected_user_text: None,
        };

        let mut history = vec![ChatMessage::user(
            "Analyze this [IMAGE:data:image/png;base64,iVBORw0KGgo=]".to_string(),
        )];
        let tools_registry: Vec<Box<dyn Tool>> = Vec::new();
        let observer = NoopObserver;

        let workspace = TempDir::new().expect("multimodal fixture workspace");
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::empty(
            workspace.path(),
            &history.last().expect("source input").content,
        )
        .await;
        let result = run_turn(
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
                model: "prx-local-model",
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
        .expect("valid multimodal payload should pass");

        assert_eq!(result, "vision-ok");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    })))
    .await;
}

/// Production incident 2026-08-22: a WhatsApp session went permanently mute.
/// The assistant had once quoted `src/channels/wacli.rs` — comment text that
/// contains a literal `[IMAGE:...]` — and that turn is replayed on every
/// later turn. Resolving it aborted the provider call before it was made, so
/// the user got nothing back. The turn must complete; only the phantom image
/// is missing.
#[tokio::test]
async fn quoted_image_marker_fossil_still_completes_the_turn() {
    // Q45: Quoted historical image marker does not alter current payload completion.
    q79_boxed_fixture_work(Box::pin(q79_boxed_fixture_work(async {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let provider = PayloadCapturingProvider {
            captured: Arc::clone(&captured),
        };

        let live_question = "N: does wacli support sending files?";
        let mut history = vec![ChatMessage::user(format!(
            "[Current session context]\n\
                 - [assistant:prx] Media markers (`[IMAGE:...]` etc.) are not mapped to `wacli send file`.\n\n\
                 {live_question}"
        ))];
        let tools_registry: Vec<Box<dyn Tool>> = Vec::new();
        let observer = NoopObserver;

        let workspace = TempDir::new().expect("multimodal fixture workspace");
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::empty(
            workspace.path(),
            &history.last().expect("source input").content,
        )
        .await;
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
                tools_registry: Arc::new(tools_registry),
                observer: &observer,
                hooks: &crate::hooks::HookManager::new(workspace.path().to_path_buf()),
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
        .expect("a quoted marker fossil must not abort the turn");

        assert_eq!(result, "answered");
        let payload = captured.lock().expect("captured payload").clone();
        let user_text: String = payload
            .iter()
            .filter(|message| message.role == "user")
            .map(|message| message.content.clone())
            .collect();
        assert!(
            user_text.contains(live_question),
            "the live question must reach the model: {user_text}"
        );
    })))
    .await;
}

#[tokio::test]
async fn run_tool_call_loop_forwards_audio_transcript_with_image_payload() {
    // Q45: Audio transcript and image reach the original vision provider together.
    q79_boxed_fixture_work(Box::pin(q79_boxed_fixture_work(async {
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = VisionProvider {
            calls: Arc::clone(&calls),
            expected_user_text: Some("Audio transcript: the package label says fragile"),
        };

        let mut history = vec![ChatMessage::user(
            "Audio transcript: the package label says fragile\nAnalyze the attached image too \
                 [IMAGE:data:image/png;base64,iVBORw0KGgo=]"
                .to_string(),
        )];
        let tools_registry: Vec<Box<dyn Tool>> = Vec::new();
        let observer = NoopObserver;

        let workspace = TempDir::new().expect("multimodal fixture workspace");
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::empty(
            workspace.path(),
            &history.last().expect("source input").content,
        )
        .await;
        let result = run_turn(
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
                model: "prx-local-model",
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
        .expect("image plus audio transcript should reach the vision provider");

        assert_eq!(result, "vision-ok");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    })))
    .await;
}

/// Payload-free logging: the reason a model gives with `stay_silent` is its
/// own free text (it may quote the user) and reaches the log only as a length
/// and digest.
#[tokio::test]
async fn a_stay_silent_reason_reaches_the_log_only_as_length_and_digest() {
    #[derive(Clone, Default)]
    struct Captured(Arc<parking_lot::Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }
    // A second, never-dropped dispatcher keeps callsite interest computed
    // from every dispatcher, so a sibling test cannot cache "never" here.
    static PLURAL_DISPATCHERS: std::sync::LazyLock<tracing::Dispatch> =
        std::sync::LazyLock::new(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
    std::sync::LazyLock::force(&PLURAL_DISPATCHERS);
    let sentinel = "SENTINEL-7f3a";
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let outcome = tokio::time::timeout(Duration::from_secs(30), async {
        let temp = TempDir::new().expect("test: temporary workspace");
        let response = format!(
            "<tool_call>\n{{\"name\":\"stay_silent\",\"arguments\":{{\"reason\":\"the user said {sentinel}\"}}}}\n</tool_call>"
        );
        let provider = ScriptedProvider::from_text_responses(vec![response.as_str()]);
        let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(crate::tools::StaySilentTool::new())];
        let mut history = vec![ChatMessage::system("sys"), ChatMessage::user("banter")];
        let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_tools(
            temp.path(),
            &history.last().expect("test: source input").content,
            Arc::clone(&tools_registry),
        )
        .await;
        run_turn(
            &mut history,
            crate::agent::turn_request::TurnRequest {
                advice: None,
                channel_name: "cli",
                scope: None,
                mode: ChatMode::default(),
                silent: true,
                expose_stay_silent: true,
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
                hooks: &crate::hooks::HookManager::new(temp.path().to_path_buf()),
                approval: None,
                approval_resolver: None,
                runtime_adapter: Some(admission.adapter()),
                memory: admission.memory_runtime(),
            },
            crate::agent::turn_request::TurnDelivery {
                cancellation: None,
                on_delta: None,
                on_tool_call: None,
            },
        )
        .await
        .map(|(outcome, _trace)| outcome)
    })
    .await
    .expect("test: the silent turn finishes within its deadline")
    .expect("test: a silent decision is a normal terminal outcome");
    let text = String::from_utf8_lossy(&captured.0.lock()).into_owned();

    assert!(
        matches!(outcome, ToolLoopOutcome::Silent { ref reason } if reason.contains(sentinel)),
        "the premise is a silent turn carrying the sentinel reason: {outcome:?}"
    );
    assert!(
        text.contains("model chose to stay silent") && text.contains("reason_len") && text.contains("reason_sha256"),
        "the silence line is captured with the reason's length and digest:\n{text}"
    );
    assert!(
        !text.contains(sentinel),
        "the stay_silent reason reached a log line:\n{text}"
    );
}

#[cfg(feature = "wasm-plugins")]
#[tokio::test]
async fn shared_tool_loop_applies_wasm_middleware_to_delivered_text_and_history() {
    // Q45: Wasm middleware transforms delivered text and persisted history consistently.
    q79_boxed_fixture_work(Box::pin(q79_boxed_fixture_work(async {
        let temp = TempDir::new().unwrap();
        let plugin_dir = temp.path().join("plugins/pipeline-middleware");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("pdk/rust/examples/pipeline-middleware");
        std::fs::copy(fixture.join("plugin.toml"), plugin_dir.join("plugin.toml")).unwrap();
        std::fs::copy(fixture.join("plugin.wasm"), plugin_dir.join("plugin.wasm")).unwrap();

        let runtime = crate::plugins::init_test_plugin_runtime(temp.path(), None)
            .await
            .unwrap();
        let hooks = crate::hooks::HookManager::new(temp.path().to_path_buf());
        hooks.set_plugin_runtime(runtime).await;
        let provider = ScriptedProvider::from_text_responses(vec!["plain response"]);
        let mut history = vec![ChatMessage::system("sys"), ChatMessage::user("hello")];
        let admission = crate::agent::turn_tests::admission::AdmittedTurn::empty(temp.path(), "hello").await;
        let (outcome, _) = run_turn(
            &mut history,
            crate::agent::turn_request::TurnRequest {
                advice: None,
                channel_name: "whatsapp",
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
                tools_registry: Arc::new(Vec::new()),
                observer: &NoopObserver,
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
        .unwrap();
        assert!(matches!(
            outcome,
            ToolLoopOutcome::Text(ref text) if text == "[wasm-middleware] plain response"
        ));
        assert_eq!(
            history.last().map(|message| message.content.as_str()),
            Some("[wasm-middleware] plain response")
        );
    })))
    .await;
}

/// `Outbound` runs exactly once per accepted, delivered turn.
///
/// The defect these cover is that outbound was invoked once per loop
/// iteration instead of once per accepted delivered turn: a tool round, a
/// corrective retry and a silent decision each bought the plugin another
/// execution — another WASM instantiation, another epoch deadline, another
/// round of whatever side effects the plugin owns.
///
/// The committed middleware fixture is the transformation under test; the
/// invocation count comes from [`outbound_middleware_calls`], because the
/// middleware chain accepts compiled components only.
#[cfg(feature = "wasm-plugins")]
mod outbound_middleware_lifecycle {
    use super::*;

    /// Install the committed middleware fixture in a temporary workspace and
    /// bind its plugin runtime to a fresh `HookManager`.
    async fn hooks_with_middleware(workspace: &Path) -> crate::hooks::HookManager {
        let plugin_dir = workspace.join("plugins/pipeline-middleware");
        std::fs::create_dir_all(&plugin_dir).expect("test: create the fixture plugin directory");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("pdk/rust/examples/pipeline-middleware");
        std::fs::copy(fixture.join("plugin.toml"), plugin_dir.join("plugin.toml"))
            .expect("test: copy the fixture manifest");
        std::fs::copy(fixture.join("plugin.wasm"), plugin_dir.join("plugin.wasm"))
            .expect("test: copy the fixture component");
        let runtime = crate::plugins::init_test_plugin_runtime(workspace, None)
            .await
            .expect("test: initialize the workspace plugin runtime");
        let hooks = crate::hooks::HookManager::new(workspace.to_path_buf());
        hooks.set_plugin_runtime(runtime).await;
        hooks
    }

    /// Occurrences of the fixture's marker, i.e. how many times this exact
    /// string was transformed by the outbound stage.
    fn marker_count(text: &str) -> usize {
        text.matches("[wasm-middleware] ").count()
    }

    /// A middleware plugin cannot put a fabricated tool-use marker into the
    /// delivered reply.
    ///
    /// The `[Used tools: ...]` guard runs above the stage, on the model's
    /// own text, so it never sees what a plugin writes. Without the strip
    /// below the stage, a plugin could put a marker into the returned text
    /// and into the in-memory history, where nothing else in the turn would
    /// take it out again.
    ///
    /// This covers the post-outbound step in isolation, not the end-to-end
    /// path: the middleware chain accepts compiled components only, and the
    /// committed fixture prefixes `[wasm-middleware] `, so no installable
    /// middleware here can produce a marker to carry through the loop.
    #[test]
    fn outbound_middleware_output_cannot_inject_a_fabricated_tool_marker() {
        assert_eq!(
            finalize_outbound_display_text("The report is ready.", "[Used tools: file_read]\nThe report is ready."),
            "The report is ready.",
            "a marker the plugin introduced must not reach the delivered text or the history"
        );
    }

    /// The strip below the stage costs nothing when there is nothing to
    /// strip: both the untouched transform and a transform that carries no
    /// marker come back borrowed.
    #[test]
    fn outbound_middleware_output_without_a_marker_is_not_reallocated() {
        assert!(
            matches!(
                finalize_outbound_display_text("The report is ready.", "The report is ready."),
                Cow::Borrowed(_)
            ),
            "middleware that changes nothing leaves text that already passed the guard above"
        );
        assert!(
            matches!(
                finalize_outbound_display_text("The report is ready.", "[wasm-middleware] The report is ready."),
                Cow::Borrowed("[wasm-middleware] The report is ready.")
            ),
            "a transform that carries no marker is delivered exactly as the plugin returned it"
        );
    }

    /// The mid-loop preamble prints pre-outbound text, and that is pinned
    /// here at source level: `print!` goes to the process stdout, which this
    /// harness gives no stable hook to capture inside a test.
    ///
    /// What this pins is the reachability, not the bytes: the one preamble
    /// statement sits below the accepted-terminal return, so it runs only on
    /// an iteration that carries tool calls — an iteration on which the
    /// outbound block, which lives above that return inside
    /// `if tool_calls.is_empty()`, never executed. What it does not pin is
    /// what the preamble actually writes to stdout.
    #[test]
    fn outbound_middleware_does_not_reach_the_mid_loop_preamble() {
        let source = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/agent/turn_engine.rs"))
            .expect("test: read the tool loop source");
        let preamble = "print!(\"{display_text}\")";
        assert_eq!(
            source.matches(preamble).count(),
            1,
            "the mid-loop preamble must stay a single statement for this guard to mean anything"
        );
        let outbound = source
            .find("MiddlewareStage::Outbound,")
            .expect("test: locate the outbound call site");
        let accepted_return = source
            .find("return Ok((ToolLoopOutcome::Text(display_text), last_turn_trace));")
            .expect("test: locate the accepted terminal return");
        let preamble_at = source.find(preamble).expect("test: locate the mid-loop preamble");
        assert!(
            outbound < accepted_return && accepted_return < preamble_at,
            "the preamble must stay below the accepted-terminal return, i.e. on the tool-call path \
                 that the outbound stage never runs on"
        );
    }

    #[tokio::test]
    async fn outbound_middleware_runs_once_after_a_tool_round() {
        Box::pin(async {
            reset_outbound_middleware_calls();
            let temp = TempDir::new().expect("test: temporary workspace");
            let hooks = hooks_with_middleware(temp.path()).await;
            let execution_order = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let provider = NativeScriptedProvider::new(vec![
                ChatResponse {
                    text: Some("Checking the report.".to_string()),
                    tool_calls: vec![ToolCall {
                        id: "call-1".to_string(),
                        name: "file_read".to_string(),
                        arguments: "{}".to_string(),
                    }],
                    reasoning_content: None,
                },
                ChatResponse {
                    text: Some("The report is ready.".to_string()),
                    tool_calls: Vec::new(),
                    reasoning_content: None,
                },
            ]);
            let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(RecordingTool {
                name: "file_read".to_string(),
                execution_order: Arc::clone(&execution_order),
            })];
            let mut history = vec![
                ChatMessage::system("sys"),
                ChatMessage::user("Use file_read to read the report."),
            ];
            let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
            let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_tools(
                temp.path(),
                &history.last().expect("source input").content,
                Arc::clone(&tools_registry),
            )
            .await;
            let (outcome, _trace) = run_turn(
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
                    hooks: &hooks,
                    approval: None,
                    approval_resolver: None,
                    runtime_adapter: Some(admission.adapter()),
                    memory: admission.memory_runtime(),
                },
                crate::agent::turn_request::TurnDelivery {
                    cancellation: None,
                    on_delta: None,
                    on_tool_call: None,
                },
            )
            .await
            .expect("test: a turn with one tool round must complete");

            assert_eq!(
                execution_order.lock().expect("test: execution order lock").as_slice(),
                ["file_read".to_string()],
                "the premise is a turn that really executed one tool round"
            );
            assert_eq!(
                outbound_middleware_calls(),
                1,
                "outbound must run once per accepted delivered turn, not once per loop iteration"
            );

            let ToolLoopOutcome::Text(ref delivered) = outcome else {
                panic!("expected a delivered text answer, got {outcome:?}");
            };
            assert_eq!(delivered, "[wasm-middleware] The report is ready.");
            assert_eq!(
                marker_count(delivered),
                1,
                "the accepted terminal text is transformed exactly once: {delivered}"
            );

            let assistant_turns: Vec<&str> = history
                .iter()
                .filter(|message| message.role == "assistant")
                .map(|message| message.content.as_str())
                .collect();
            assert_eq!(
                assistant_turns.len(),
                2,
                "one tool-requesting turn and one delivered turn: {history:?}"
            );
            assert!(
                marker_count(assistant_turns[0]) == 0 && assistant_turns[0].contains("Checking the report."),
                "the tool-call iteration keeps its pre-outbound representation: {:?}",
                assistant_turns[0]
            );
            assert_eq!(
                assistant_turns[1], delivered,
                "the accepted terminal text is stored once and returned once"
            );
            assert_eq!(
                history
                    .iter()
                    .filter(|message| message.content.contains("[wasm-middleware] "))
                    .count(),
                1,
                "only the delivered turn carries a transformation: {history:?}"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn outbound_middleware_skips_corrective_retry_responses() {
        // Q52: evidence prerequisite only; preserve fabricated-marker retry must not reach outbound middleware.
        q79_boxed_fixture_work(Box::pin(q79_boxed_fixture_work(async {
            reset_outbound_middleware_calls();
            let temp = TempDir::new().expect("test: temporary workspace");
            let hooks = hooks_with_middleware(temp.path()).await;
            // The first response is a tool-summary-only line, which the terminal
            // branch rejects and replaces with one corrective retry. It is never
            // delivered, so it must never reach the outbound stage.
            let provider =
                ScriptedProvider::from_text_responses(vec!["[Used tools: file_read]", "The report is ready."]);
            let remaining = Arc::clone(&provider.responses);
            let mut history = vec![ChatMessage::system("sys"), ChatMessage::user("read the report")];
            let admission = crate::agent::turn_tests::admission::AdmittedTurn::empty(
                temp.path(),
                &history.last().expect("source input").content,
            )
            .await;
            let (outcome, _trace) = run_turn(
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
                    tools_registry: Arc::new(Vec::new()),
                    observer: &NoopObserver,
                    hooks: &hooks,
                    approval: None,
                    approval_resolver: None,
                    runtime_adapter: Some(admission.adapter()),
                    memory: admission.memory_runtime(),
                },
                crate::agent::turn_request::TurnDelivery {
                    cancellation: None,
                    on_delta: None,
                    on_tool_call: None,
                },
            )
            .await
            .expect("test: the corrective retry must produce a deliverable answer");

            assert_eq!(
                remaining.lock().expect("test: responses lock").len(),
                0,
                "the premise is a rejected response followed by an accepted one (two provider calls)"
            );
            assert_eq!(
                outbound_middleware_calls(),
                1,
                "a response a corrective retry replaces is never delivered, so outbound must not run on it"
            );
            assert!(
                matches!(outcome, ToolLoopOutcome::Text(ref text) if text == "[wasm-middleware] The report is ready."),
                "only the accepted response is transformed: {outcome:?}"
            );
            assert_eq!(
                history.last().map(|message| message.content.as_str()),
                Some("[wasm-middleware] The report is ready.")
            );
        })))
        .await;
    }

    #[tokio::test]
    async fn outbound_middleware_skips_silent_non_delivery() {
        // Q45: Middleware delivery accounting omits intentional silent non-delivery.
        Box::pin(async {
            reset_outbound_middleware_calls();
            let temp = TempDir::new().expect("test: temporary workspace");
            let hooks = hooks_with_middleware(temp.path()).await;
            let provider = ScriptedProvider::from_text_responses(vec![
                "<tool_call>\n{\"name\":\"stay_silent\",\"arguments\":{\"reason\":\"off-topic banter\"}}\n</tool_call>",
            ]);
            let tools_registry: Vec<Box<dyn Tool>> = vec![Box::new(crate::tools::StaySilentTool::new())];
            let mut history = vec![ChatMessage::system("sys"), ChatMessage::user("banter")];
            let tools_registry = crate::agent::turn_tests::admission::registry_with_search(tools_registry);
            let admission = crate::agent::turn_tests::admission::AdmittedTurn::with_tools(
                temp.path(),
                &history.last().expect("source input").content,
                Arc::clone(&tools_registry),
            )
            .await;
            let (outcome, _trace) = run_turn(
                &mut history,
                crate::agent::turn_request::TurnRequest {
                    advice: None,
                    channel_name: "cli",
                    scope: None,
                    mode: ChatMode::default(),
                    silent: true,
                    expose_stay_silent: true,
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
                    hooks: &hooks,
                    approval: None,
                    approval_resolver: None,
                    runtime_adapter: Some(admission.adapter()),
                    memory: admission.memory_runtime(),
                },
                crate::agent::turn_request::TurnDelivery {
                    cancellation: None,
                    on_delta: None,
                    on_tool_call: None,
                },
            )
            .await
            .expect("test: a silent decision is a normal terminal outcome");

            assert!(
                matches!(outcome, ToolLoopOutcome::Silent { .. }),
                "the premise is a silent turn: {outcome:?}"
            );
            assert_eq!(
                outbound_middleware_calls(),
                0,
                "a turn that delivers nothing must not run the outbound stage"
            );
            assert_eq!(
                history.len(),
                2,
                "a silent turn leaves no assistant trace to transform: {history:?}"
            );
        })
        .await;
    }
}
