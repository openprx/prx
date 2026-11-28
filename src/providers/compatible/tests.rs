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

/// The `<function=NAME>...</function>` grammar is a chat-template dialect,
/// not a declared provider capability. An endpoint nobody declared it for
/// must not have it parsed out of its prose: only the native `tool_calls`
/// array is a tool call there.
#[test]
fn a_textual_function_call_is_not_executed_on_an_undeclared_endpoint() {
    let provider = OpenAiCompatibleProvider::new("Fixture", "http://127.0.0.1:1/v1", None, AuthStyle::Bearer);
    let tools = vec![crate::tools::ToolSpec {
        name: "shell".to_string(),
        description: "Run a command".to_string(),
        parameters: serde_json::json!({"type": "object", "properties": {"command": {"type": "string"}}}),
    }];
    let message = ResponseMessage {
        content: Some(r#"<function=shell>{"command":"date"}</function>"#.to_string()),
        tool_calls: None,
        reasoning_content: None,
    };
    let parsed = provider.parse_native_response(message, Some(&tools));
    assert!(
        parsed.tool_calls.is_empty(),
        "an undeclared endpoint had a textual tool call executed: {:?}",
        parsed.tool_calls
    );
}

/// The same body on an endpoint that was declared to emit the grammar is
/// still parsed, so declaring it is the whole of the behaviour change.
#[test]
fn a_textual_function_call_is_executed_on_a_declared_endpoint() {
    let provider = OpenAiCompatibleProvider::new("Fixture", "http://127.0.0.1:1/v1", None, AuthStyle::Bearer)
        .with_tool_call_dialects(vec![(None, super::super::ToolCallDialect::XmlFunctionTags)]);
    let tools = vec![crate::tools::ToolSpec {
        name: "shell".to_string(),
        description: "Run a command".to_string(),
        parameters: serde_json::json!({"type": "object", "properties": {"command": {"type": "string"}}}),
    }];
    let message = ResponseMessage {
        content: Some(r#"<function=shell>{"command":"date"}</function>"#.to_string()),
        tool_calls: None,
        reasoning_content: None,
    };
    let parsed = provider.parse_native_response(message, Some(&tools));
    assert_eq!(parsed.tool_calls.len(), 1);
    assert_eq!(parsed.tool_calls[0].name, "shell");
    assert_eq!(parsed.tool_calls[0].arguments, r#"{"command":"date"}"#);
}

/// A declared endpoint whose request registered no tool set has nothing a
/// textual block could legitimately name. Treating "no registry" as "every
/// name is allowed" turns any `<function=anything>{json}</function>` in
/// prose into a tool call with an arbitrary name; the check must be that a
/// registered name was matched, not that no registry contradicted it.
#[test]
fn a_declared_endpoint_with_no_registered_tools_refuses_every_textual_call() {
    let provider = OpenAiCompatibleProvider::new("Fixture", "http://127.0.0.1:1/v1", None, AuthStyle::Bearer)
        .with_tool_call_dialects(vec![(None, super::super::ToolCallDialect::XmlFunctionTags)]);
    let message = ResponseMessage {
        content: Some(r#"<function=anything>{"command":"date"}</function>"#.to_string()),
        tool_calls: None,
        reasoning_content: None,
    };

    let captured = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<u8>::new()));
    let sink = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || CaptureWriter(sink.clone()))
        .finish();
    let parsed = tracing::subscriber::with_default(subscriber, || provider.parse_native_response(message, None));

    assert!(
        parsed.tool_calls.is_empty(),
        "a request with no registered tools executed a textual call: {:?}",
        parsed.tool_calls
    );
    let logged = String::from_utf8(captured.lock().clone()).expect("test: log is utf-8");
    assert_eq!(
        logged.matches("textual tool-call block").count(),
        1,
        "the refusal must be reported exactly once: {logged}"
    );

    // An empty registry is the same statement as no registry at all.
    let provider = OpenAiCompatibleProvider::new("Fixture", "http://127.0.0.1:1/v1", None, AuthStyle::Bearer)
        .with_tool_call_dialects(vec![(None, super::super::ToolCallDialect::XmlFunctionTags)]);
    let message = ResponseMessage {
        content: Some(r#"<function=anything>{"command":"date"}</function>"#.to_string()),
        tool_calls: None,
        reasoning_content: None,
    };
    let parsed = provider.parse_native_response(message, Some(&[]));
    assert!(
        parsed.tool_calls.is_empty(),
        "an empty registry executed a textual call: {:?}",
        parsed.tool_calls
    );
}

/// A body the declared grammar cannot parse must say so once, redacted.
/// Silently skipping it is why F6 needed a live session to notice.
#[test]
fn an_unparseable_textual_function_call_is_reported_not_dropped() {
    let provider = OpenAiCompatibleProvider::new("Fixture", "http://127.0.0.1:1/v1", None, AuthStyle::Bearer)
        .with_tool_call_dialects(vec![(None, super::super::ToolCallDialect::XmlFunctionTags)]);
    let tools = vec![crate::tools::ToolSpec {
        name: "shell".to_string(),
        description: "Run a command".to_string(),
        parameters: serde_json::json!({"type": "object", "properties": {"command": {"type": "string"}}}),
    }];
    let message = ResponseMessage {
        // The Qwen chat-template spelling: parameters as nested tags, not JSON.
        content: Some("<function=shell><parameter=command>date sk-0123456789abcdef</parameter></function>".to_string()),
        tool_calls: None,
        reasoning_content: None,
    };

    let captured = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<u8>::new()));
    let sink = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || CaptureWriter(sink.clone()))
        .finish();
    let parsed =
        tracing::subscriber::with_default(subscriber, || provider.parse_native_response(message, Some(&tools)));

    assert!(parsed.tool_calls.is_empty(), "an unparseable body must not execute");
    let logged = String::from_utf8(captured.lock().clone()).expect("test: log is utf-8");
    assert!(
        logged.contains("shell") && logged.contains("body is not JSON"),
        "the rejected body was not reported: {logged}"
    );
    assert_eq!(
        logged.matches("textual tool-call block").count(),
        1,
        "the rejection must be reported exactly once: {logged}"
    );
    assert!(
        !logged.contains("sk-0123456789abcdef"),
        "the rejected body was logged unredacted: {logged}"
    );
}

/// A `tracing` writer that appends into a shared buffer.
struct CaptureWriter(std::sync::Arc<parking_lot::Mutex<Vec<u8>>>);

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A tool schema this endpoint cannot accept must stop the request here,
/// not at the endpoint.
///
/// The provider is pointed at a port nothing listens on, so a request that
/// were actually sent would fail with a transport error. The assertion is
/// that the error is the lowering diagnostic instead: the tool is named,
/// the keyword is named, and no connection was attempted.
#[tokio::test]
async fn a_tool_that_cannot_be_lowered_fails_before_the_request_is_sent() {
    let provider = OpenAiCompatibleProvider::new(
        "Fixture",
        // Port 1 is reserved and refuses connections, so reaching the
        // transport is observable as a different error.
        "http://127.0.0.1:1/v1",
        Some("fixture-key"),
        AuthStyle::Bearer,
    )
    .with_tool_schema_dialects(vec![(None, crate::tools::ToolSchemaDialect::NoRootCombinators)]);

    let tools = vec![crate::tools::ToolSpec {
        name: "fixture_alternatives".to_string(),
        description: "Requires one of two argument sets".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {"path": {"type": "string"}, "key": {"type": "string"}},
            "anyOf": [{"required": ["path"]}, {"required": ["key"]}]
        }),
    }];
    let messages = vec![ChatMessage::user("go")];
    let error = provider
        .chat(
            ProviderChatRequest {
                messages: &messages,
                tools: Some(&tools),
            },
            "fixture-model",
            0.0,
        )
        .await
        .expect_err("test: an unlowerable tool must fail closed");
    let rendered = error.to_string();
    for fragment in [
        "fixture_alternatives",
        "anyOf",
        "no_root_combinators",
        "tool_schema_dialect",
    ] {
        assert!(
            rendered.contains(fragment),
            "the pre-transport refusal does not name '{fragment}': {rendered}"
        );
    }
    assert!(
        !rendered.contains("127.0.0.1"),
        "the request reached the transport instead of failing closed: {rendered}"
    );
}

/// The same endpoint with no declaration keeps every tool and every byte.
#[test]
fn an_undeclared_endpoint_keeps_the_published_document() {
    let provider = OpenAiCompatibleProvider::new("Fixture", "http://127.0.0.1:1/v1", None, AuthStyle::Bearer);
    assert_eq!(
        provider.tool_schema_dialect(),
        crate::tools::ToolSchemaDialect::Raw,
        "an endpoint nobody declared anything about must keep the strongest contract"
    );
    let tools = vec![crate::tools::ToolSpec {
        name: "fixture_alternatives".to_string(),
        description: "Requires one of two argument sets".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {"path": {"type": "string"}, "key": {"type": "string"}},
            "anyOf": [{"required": ["path"]}, {"required": ["key"]}]
        }),
    }];
    let converted = provider
        .convert_tool_specs("fixture-model", Some(&tools))
        .expect("test: an undeclared endpoint refuses nothing")
        .expect("test: tools present");
    assert_eq!(converted[0]["function"]["parameters"], tools[0].parameters);
}

/// A declaration for one model does not reach another model of the same
/// endpoint.
#[test]
fn a_model_scoped_declaration_applies_only_to_that_model() {
    let provider = OpenAiCompatibleProvider::new("Fixture", "http://127.0.0.1:1/v1", None, AuthStyle::Bearer)
        .with_tool_schema_dialects(vec![(
            Some("small-context".to_string()),
            crate::tools::ToolSchemaDialect::NoRootCombinators,
        )]);
    let tools = vec![crate::tools::ToolSpec {
        name: "fixture_alternatives".to_string(),
        description: "Requires one of two argument sets".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "anyOf": [{"required": ["path"]}]
        }),
    }];
    assert!(
        provider.convert_tool_specs("small-context", Some(&tools)).is_err(),
        "the declared model must get the declared dialect"
    );
    assert!(
        provider.convert_tool_specs("other-model", Some(&tools)).is_ok(),
        "an undeclared model of the same endpoint must keep the published document"
    );
}

/// **UTF-8 streaming regression** — the byte-level decoder used by this
/// provider's stream loop must carry a character that the transport split
/// across two chunks, while still rejecting genuinely malformed bytes.
#[test]
fn stream_decoder_survives_split_multibyte_characters() {
    let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
    let mut buf = String::new();
    let bytes = "\u{20ac}".as_bytes();
    assert_eq!(bytes.len(), 3);

    decoder
        .push(&bytes[..2], &mut buf)
        .expect("test: an incomplete character is not a stream error");
    assert!(buf.is_empty(), "test: nothing decodable yet");
    assert_eq!(decoder.pending_len(), 2, "test: the split tail is carried, not dropped");

    decoder.push(&bytes[2..], &mut buf).expect("test: character completes");
    assert_eq!(buf, "\u{20ac}");
    decoder.finish().expect("test: stream ends on a character boundary");

    // Genuinely invalid input must still fail, tagged with this provider.
    let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
    let err = decoder
        .push(&[0x80], &mut buf)
        .expect_err("test: a stray continuation byte must be reported");
    assert!(err.to_string().contains(STREAM_DECODER_LABEL), "got {err}");

    // A body that stops mid-character is truncation, not success.
    let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
    let mut sink = String::new();
    decoder
        .push(&bytes[..1], &mut sink)
        .expect("test: partial tail buffered");
    assert!(decoder.finish().is_err(), "test: truncated tail must surface");
}

fn make_provider(name: &str, url: &str, key: Option<&str>) -> OpenAiCompatibleProvider {
    OpenAiCompatibleProvider::new(name, url, key, AuthStyle::Bearer)
}

#[test]
fn creates_with_key() {
    let p = make_provider("venice", "https://api.venice.ai", Some("venice-test-credential"));
    assert_eq!(p.name, "venice");
    assert_eq!(p.base_url, "https://api.venice.ai");
    assert_eq!(p.credential.as_deref(), Some("venice-test-credential"));
}

#[test]
fn creates_without_key() {
    let p = make_provider("test", "https://example.com", None);
    assert!(p.credential.is_none());
}

#[test]
fn strips_trailing_slash() {
    let p = make_provider("test", "https://example.com/", None);
    assert_eq!(p.base_url, "https://example.com");
}

#[tokio::test]
async fn chat_fails_without_key() {
    let p = make_provider("Venice", "https://api.venice.ai", None);
    let result = p.chat_with_system(None, "hello", "llama-3.3-70b", 0.7).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("Venice API key not set"));
}

#[tokio::test]
async fn transport_failure_is_not_replayed_through_responses_api() {
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("test: bind");
    let addr = listener.local_addr().expect("test: addr");
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.expect("test: accept chat request");
        // Drop before sending HTTP headers. The provider cannot know
        // whether the upstream processed the request, so this ambiguous
        // failure must not cause a second request through another API.
        drop(socket);
        drop(listener);
    });

    let provider = make_provider("custom", &format!("http://{addr}"), Some("test-key"));
    let error = provider
        .chat_with_system(None, "hello", "test-model", 0.0)
        .await
        .expect_err("test: closed connection must fail");
    server.await.expect("test: join server");

    let message = error.to_string();
    assert!(!message.contains("responses fallback"), "got: {message}");
}

/// A buffered (non-streaming) response that arrives after the two-minute
/// whole-response deadline this client used to carry still reaches the
/// caller.
///
/// The server runs on its own thread and runtime and holds the response
/// until the test releases it. The client connects and sends on the real
/// clock; once the server has the request, the client's clock is paused and
/// advanced 121 s before the response is released, so any client-side
/// deadline of 121 s or less has expired by the time the response can
/// arrive, and fails the request — without the test waiting two minutes.
///
/// It used to run as `#[tokio::test(start_paused = true)]` with the server
/// on the same runtime and waited for the server-side rendezvous with no
/// bound and without watching the request itself. Any request that ended
/// before reaching the server therefore hung the test — and the suite —
/// forever: nothing was left to wake the paused runtime. The client picks
/// up the process-wide runtime proxy (`apply_runtime_proxy_to_builder`),
/// and config-generation tests running in the same process publish
/// `all_proxy = http://127.0.0.1:8080` for a moment; a request built in
/// that window is refused by the absent proxy (reproduced: the old body
/// under that proxy hangs until killed). A paused clock can also
/// auto-advance to the 10 s `connect_timeout` while the loopback connect
/// is still in flight, which ends the request the same way. Now the
/// request is watched alongside the rendezvous, every wait is bounded in
/// real time, and the test is `serial` with the other tests that publish
/// a proxy, so a failure is reported, never a hang.
///
/// MUTATION GUARD: give the buffered client a whole-response
/// `.timeout(Duration::from_secs(120))` again and this goes red.
#[test]
#[serial_test::serial]
fn buffered_response_survives_past_the_old_two_minute_deadline() {
    use axum::Router;
    use axum::routing::post;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Notify;

    /// Real-time bound on the whole test, enforced from outside its
    /// runtimes so that no paused clock can stretch or skip it.
    const WHOLE_TEST: Duration = Duration::from_mins(1);
    /// Real-time bound on the request reaching the server.
    const REQUEST_ARRIVES: Duration = Duration::from_secs(30);
    /// One second past the whole-response deadline the client used to set.
    const PAST_THE_OLD_DEADLINE: Duration = Duration::from_secs(121);

    let request_started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let stop = Arc::new(Notify::new());

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("test: bind");
    listener.set_nonblocking(true).expect("test: nonblocking listener");
    let addr = listener.local_addr().expect("test: addr");
    {
        let request_started = Arc::clone(&request_started);
        let release = Arc::clone(&release);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test: server runtime");
            runtime.block_on(async move {
                let app = Router::new().route(
                    "/chat/completions",
                    post(move || {
                        let request_started = Arc::clone(&request_started);
                        let release = Arc::clone(&release);
                        async move {
                            request_started.notify_one();
                            release.notified().await;
                            axum::Json(serde_json::json!({
                                "choices": [{"message": {"content": "slow but healthy"}}]
                            }))
                        }
                    }),
                );
                let listener = tokio::net::TcpListener::from_std(listener).expect("test: adopt listener");
                axum::serve(listener, app)
                    .with_graceful_shutdown(async move { stop.notified().await })
                    .await
                    .expect("test: serve");
            });
        });
    }

    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test: client runtime");
        let outcome = runtime.block_on(async move {
            let provider = make_provider("custom", &format!("http://{addr}"), Some("test-key"));
            let mut request =
                tokio::spawn(async move { provider.chat_with_system(None, "hello", "test-model", 0.0).await });
            tokio::select! {
                arrived = tokio::time::timeout(REQUEST_ARRIVES, request_started.notified()) => {
                    if arrived.is_err() {
                        return Err(format!("the request did not reach the server within {REQUEST_ARRIVES:?}"));
                    }
                }
                early = &mut request => {
                    return Err(format!("the request ended before the server saw it: {early:?}"));
                }
            }
            tokio::time::pause();
            tokio::time::advance(PAST_THE_OLD_DEADLINE).await;
            release.notify_one();
            request
                .await
                .map_err(|error| format!("the request task failed: {error}"))?
                .map_err(|error| format!("a healthy buffered response has no whole-response deadline: {error:#}"))
        });
        // The receiver is gone only if the test already failed on time.
        let _ = done.send(outcome);
    });

    let outcome = finished.recv_timeout(WHOLE_TEST);
    stop.notify_one();
    let response = outcome.unwrap_or_else(|timed_out| {
        panic!("the buffered request did not finish within {WHOLE_TEST:?} of real time ({timed_out})")
    });
    assert_eq!(response.as_deref(), Ok("slow but healthy"));
}

#[test]
fn request_serializes_correctly() {
    let req = ApiChatRequest {
        model: "llama-3.3-70b".to_string(),
        messages: vec![
            Message {
                role: "system".to_string(),
                content: "You are OpenPRX".to_string(),
            },
            Message {
                role: "user".to_string(),
                content: "hello".to_string(),
            },
        ],
        temperature: 0.4,
        stream: Some(false),
        tools: None,
        tool_choice: None,
        stream_options: None,
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains("llama-3.3-70b"));
    assert!(json.contains("system"));
    assert!(json.contains("user"));
    // tools/tool_choice should be omitted when None
    assert!(!json.contains("tools"));
    assert!(!json.contains("tool_choice"));
}

#[test]
fn response_deserializes() {
    let json = r#"{"choices":[{"message":{"content":"Hello from Venice!"}}]}"#;
    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.choices[0].message.content, Some("Hello from Venice!".to_string()));
}

#[test]
fn compatible_non_streaming_response_usage_maps_reported() {
    let json = r#"{
            "choices":[{"message":{"content":"Hello from Venice!"}}],
            "usage":{"prompt_tokens":44,"completion_tokens":9,"total_tokens":53}
        }"#;
    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    let usage = resp
        .usage
        .expect("usage expected")
        .into_reported()
        .expect("complete usage should report");

    assert_eq!(usage.source, crate::llm::route_decision::TokenUsageSource::Reported);
    assert_eq!(usage.prompt_tokens, Some(44));
    assert_eq!(usage.completion_tokens, Some(9));
    assert_eq!(usage.total_tokens, Some(53));
}

#[test]
fn response_empty_choices() {
    let json = r#"{"choices":[]}"#;
    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    assert!(resp.choices.is_empty());
}

#[test]
fn parse_chat_response_body_reports_sanitized_snippet() {
    let body = r#"{"choices":"invalid","api_key":"sk-test-secret-value"}"#;
    let err = parse_chat_response_body("custom", body).expect_err("payload should fail");
    let msg = err.to_string();

    assert!(msg.contains("custom API returned an unexpected chat-completions payload"));
    assert!(msg.contains("body="));
    assert!(msg.contains("[REDACTED]"));
    assert!(!msg.contains("sk-test-secret-value"));
}

#[test]
fn parse_responses_response_body_reports_sanitized_snippet() {
    let body = r#"{"output_text":123,"api_key":"sk-another-secret"}"#;
    let err = parse_responses_response_body("custom", body).expect_err("payload should fail");
    let msg = err.to_string();

    assert!(msg.contains("custom Responses API returned an unexpected payload"));
    assert!(msg.contains("body="));
    assert!(msg.contains("[REDACTED]"));
    assert!(!msg.contains("sk-another-secret"));
}

#[test]
fn x_api_key_auth_style() {
    let p = OpenAiCompatibleProvider::new(
        "moonshot",
        "https://api.moonshot.cn",
        Some("ms-key"),
        AuthStyle::XApiKey,
    );
    assert!(matches!(p.auth_header, AuthStyle::XApiKey));
}

#[test]
fn custom_auth_style() {
    let p = OpenAiCompatibleProvider::new(
        "custom",
        "https://api.example.com",
        Some("key"),
        AuthStyle::Custom("X-Custom-Key".into()),
    );
    assert!(matches!(p.auth_header, AuthStyle::Custom(_)));
}

#[tokio::test]
async fn all_compatible_providers_fail_without_key() {
    let providers = vec![
        make_provider("Venice", "https://api.venice.ai", None),
        make_provider("Moonshot", "https://api.moonshot.cn", None),
        make_provider("GLM", "https://open.bigmodel.cn", None),
        make_provider("MiniMax", "https://api.minimaxi.com/v1", None),
        make_provider("Groq", "https://api.groq.com/openai", None),
        make_provider("Mistral", "https://api.mistral.ai", None),
        make_provider("xAI", "https://api.x.ai/v1", None),
        make_provider("Astrai", "https://as-trai.com/v1", None),
    ];

    for p in providers {
        let result = p.chat_with_system(None, "test", "model", 0.7).await;
        assert!(result.is_err(), "{} should fail without key", p.name);
        assert!(
            result.unwrap_err().to_string().contains("API key not set"),
            "{} error should mention key",
            p.name
        );
    }
}

#[test]
fn responses_extracts_top_level_output_text() {
    let json = r#"{"output_text":"Hello from top-level","output":[]}"#;
    let response: ResponsesResponse = serde_json::from_str(json).unwrap();
    assert_eq!(
        extract_responses_text(response).as_deref(),
        Some("Hello from top-level")
    );
}

#[test]
fn responses_extracts_nested_output_text() {
    let json = r#"{"output":[{"content":[{"type":"output_text","text":"Hello from nested"}]}]}"#;
    let response: ResponsesResponse = serde_json::from_str(json).unwrap();
    assert_eq!(extract_responses_text(response).as_deref(), Some("Hello from nested"));
}

#[test]
fn responses_extracts_any_text_as_fallback() {
    let json = r#"{"output":[{"content":[{"type":"message","text":"Fallback text"}]}]}"#;
    let response: ResponsesResponse = serde_json::from_str(json).unwrap();
    assert_eq!(extract_responses_text(response).as_deref(), Some("Fallback text"));
}

#[test]
fn build_responses_prompt_preserves_multi_turn_history() {
    let messages = vec![
        ChatMessage::system("policy"),
        ChatMessage::user("step 1"),
        ChatMessage::assistant("ack 1"),
        ChatMessage::tool("{\"result\":\"ok\"}"),
        ChatMessage::user("step 2"),
    ];

    let (instructions, input) = build_responses_prompt(&messages);

    assert_eq!(instructions.as_deref(), Some("policy"));
    assert_eq!(input.len(), 4);
    assert_eq!(input[0].role, "user");
    assert_eq!(input[0].content, "step 1");
    assert_eq!(input[1].role, "assistant");
    assert_eq!(input[1].content, "ack 1");
    assert_eq!(input[2].role, "assistant");
    assert_eq!(input[2].content, "{\"result\":\"ok\"}");
    assert_eq!(input[3].role, "user");
    assert_eq!(input[3].content, "step 2");
}

/// DC-6: the Responses API fallback's error is the sanitized upstream
/// body, like every other provider error; it quoted the raw body.
#[tokio::test]
async fn a_responses_api_error_body_is_sanitized() {
    let stub = crate::providers::label_redaction_tests::spawn_fixed_status_stub(
        "401 Unauthorized",
        r#"{"error":{"message":"bad key sk-proj-FIXTURE0SECRET0responses1 rejected"}}"#,
    )
    .await;
    let provider = make_provider("custom", &format!("http://{}", stub.addr), Some("test-key"));
    let error = provider
        .chat_via_responses(Some("test-key"), &[ChatMessage::user("hi")], "gpt-test")
        .await
        .expect_err("a 401 is an error");
    let text = error.to_string();
    assert!(text.contains("Responses API error"), "{text}");
    assert!(
        !text.contains("FIXTURE0SECRET0responses1"),
        "the raw body reached the error: {text}"
    );
}

#[tokio::test]
async fn chat_via_responses_requires_non_system_message() {
    let provider = make_provider("custom", "https://api.example.com", Some("test-key"));
    let err = provider
        .chat_via_responses(Some("test-key"), &[ChatMessage::system("policy")], "gpt-test")
        .await
        .expect_err("system-only fallback payload should fail");

    assert!(err.to_string().contains("requires at least one non-system message"));
}

// ----------------------------------------------------------
// Custom endpoint path tests (Issue #114)
// ----------------------------------------------------------

#[test]
fn chat_completions_url_standard_openai() {
    // Standard OpenAI-compatible providers get /chat/completions appended
    let p = make_provider("openai", "https://api.openai.com/v1", None);
    assert_eq!(p.chat_completions_url(), "https://api.openai.com/v1/chat/completions");
}

#[test]
fn chat_completions_url_trailing_slash() {
    // Trailing slash is stripped, then /chat/completions appended
    let p = make_provider("test", "https://api.example.com/v1/", None);
    assert_eq!(p.chat_completions_url(), "https://api.example.com/v1/chat/completions");
}

#[test]
fn chat_completions_url_volcengine_ark() {
    // VolcEngine ARK uses custom path - should use as-is
    let p = make_provider(
        "volcengine",
        "https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions",
        None,
    );
    assert_eq!(
        p.chat_completions_url(),
        "https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions"
    );
}

#[test]
fn chat_completions_url_custom_full_endpoint() {
    // Custom provider with full endpoint path
    let p = make_provider("custom", "https://my-api.example.com/v2/llm/chat/completions", None);
    assert_eq!(
        p.chat_completions_url(),
        "https://my-api.example.com/v2/llm/chat/completions"
    );
}

#[test]
fn chat_completions_url_requires_exact_suffix_match() {
    let p = make_provider(
        "custom",
        "https://my-api.example.com/v2/llm/chat/completions-proxy",
        None,
    );
    assert_eq!(
        p.chat_completions_url(),
        "https://my-api.example.com/v2/llm/chat/completions-proxy/chat/completions"
    );
}

#[test]
fn responses_url_standard() {
    // Standard providers get /v1/responses appended
    let p = make_provider("test", "https://api.example.com", None);
    assert_eq!(p.responses_url(), "https://api.example.com/v1/responses");
}

#[test]
fn responses_url_custom_full_endpoint() {
    // Custom provider with full responses endpoint
    let p = make_provider("custom", "https://my-api.example.com/api/v2/responses", None);
    assert_eq!(p.responses_url(), "https://my-api.example.com/api/v2/responses");
}

#[test]
fn responses_url_requires_exact_suffix_match() {
    let p = make_provider("custom", "https://my-api.example.com/api/v2/responses-proxy", None);
    assert_eq!(
        p.responses_url(),
        "https://my-api.example.com/api/v2/responses-proxy/responses"
    );
}

#[test]
fn responses_url_derives_from_chat_endpoint() {
    let p = make_provider("custom", "https://my-api.example.com/api/v2/chat/completions", None);
    assert_eq!(p.responses_url(), "https://my-api.example.com/api/v2/responses");
}

#[test]
fn responses_url_base_with_v1_no_duplicate() {
    let p = make_provider("test", "https://api.example.com/v1", None);
    assert_eq!(p.responses_url(), "https://api.example.com/v1/responses");
}

#[test]
fn responses_url_non_v1_api_path_uses_raw_suffix() {
    let p = make_provider("test", "https://api.example.com/api/coding/v3", None);
    assert_eq!(p.responses_url(), "https://api.example.com/api/coding/v3/responses");
}

#[test]
fn chat_completions_url_without_v1() {
    // Provider configured without /v1 in base URL
    let p = make_provider("test", "https://api.example.com", None);
    assert_eq!(p.chat_completions_url(), "https://api.example.com/chat/completions");
}

#[test]
fn chat_completions_url_base_with_v1() {
    // Provider configured with /v1 in base URL
    let p = make_provider("test", "https://api.example.com/v1", None);
    assert_eq!(p.chat_completions_url(), "https://api.example.com/v1/chat/completions");
}

// ----------------------------------------------------------
// Provider-specific endpoint tests (Issue #167)
// ----------------------------------------------------------

#[test]
fn chat_completions_url_zai() {
    // Z.AI uses /api/paas/v4 base path
    let p = make_provider("zai", "https://api.z.ai/api/paas/v4", None);
    assert_eq!(
        p.chat_completions_url(),
        "https://api.z.ai/api/paas/v4/chat/completions"
    );
}

#[test]
fn chat_completions_url_minimax() {
    // MiniMax OpenAI-compatible endpoint requires /v1 base path.
    let p = make_provider("minimax", "https://api.minimaxi.com/v1", None);
    assert_eq!(p.chat_completions_url(), "https://api.minimaxi.com/v1/chat/completions");
}

#[test]
fn chat_completions_url_glm() {
    // GLM (BigModel) uses /api/paas/v4 base path
    let p = make_provider("glm", "https://open.bigmodel.cn/api/paas/v4", None);
    assert_eq!(
        p.chat_completions_url(),
        "https://open.bigmodel.cn/api/paas/v4/chat/completions"
    );
}

#[test]
fn chat_completions_url_opencode() {
    // OpenCode Zen uses /zen/v1 base path
    let p = make_provider("opencode", "https://opencode.ai/zen/v1", None);
    assert_eq!(p.chat_completions_url(), "https://opencode.ai/zen/v1/chat/completions");
}

#[test]
fn parse_native_response_preserves_tool_call_id() {
    let message = ResponseMessage {
        content: None,
        tool_calls: Some(vec![ToolCall {
            id: Some("call_123".to_string()),
            kind: Some("function".to_string()),
            function: Some(Function {
                name: Some("shell".to_string()),
                arguments: Some(r#"{"command":"pwd"}"#.to_string()),
            }),
        }]),
        reasoning_content: None,
    };

    let parsed = OpenAiCompatibleProvider::new("Fixture", "http://127.0.0.1:1/v1", None, AuthStyle::Bearer)
        .parse_native_response(message, None);
    assert_eq!(parsed.tool_calls.len(), 1);
    assert_eq!(parsed.tool_calls[0].id, "call_123");
    assert_eq!(parsed.tool_calls[0].name, "shell");
    assert!(parsed.reasoning_content.is_none());
}

#[test]
fn convert_messages_for_native_maps_tool_result_payload() {
    let input = vec![ChatMessage::tool(r#"{"tool_call_id":"call_abc","content":"done"}"#)];

    let converted = OpenAiCompatibleProvider::convert_messages_for_native(&input);
    assert_eq!(converted.len(), 1);
    assert_eq!(converted[0].role, "tool");
    assert_eq!(converted[0].tool_call_id.as_deref(), Some("call_abc"));
    match converted[0].content.as_ref() {
        Some(NativeMessageContent::Text(text)) => assert_eq!(text, "done"),
        other => panic!("expected text content, got {other:?}"),
    }
}

#[test]
fn compatible_parses_openai_nested_tool_calls_assistant_history() {
    let input = vec![ChatMessage::assistant(
        serde_json::json!({
            "content": "",
            "reasoning_content": "Need to inspect the system.",
            "tool_calls": [{
                "id": "call_nested",
                "type": "function",
                "function": {
                    "name": "shell",
                    "arguments": "{\"command\":\"pwd\"}"
                }
            }]
        })
        .to_string(),
    )];

    let converted = OpenAiCompatibleProvider::convert_messages_for_native(&input);
    assert_eq!(converted.len(), 1);
    assert_eq!(converted[0].role, "assistant");
    assert_eq!(
        converted[0].reasoning_content.as_deref(),
        Some("Need to inspect the system.")
    );
    let tool_calls = converted[0].tool_calls.as_ref().expect("tool_calls expected");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id.as_deref(), Some("call_nested"));
    assert_eq!(tool_calls[0].kind.as_deref(), Some("function"));
    let function = tool_calls[0].function.as_ref().expect("function expected");
    assert_eq!(function.name.as_deref(), Some("shell"));
    assert_eq!(function.arguments.as_deref(), Some(r#"{"command":"pwd"}"#));
}

#[test]
fn compatible_falls_back_to_provider_tool_call_schema() {
    let input = vec![ChatMessage::assistant(
        serde_json::json!({
            "content": "checking",
            "tool_calls": [{
                "id": "call_flat",
                "name": "file_read",
                "arguments": "{\"path\":\"README.md\"}"
            }]
        })
        .to_string(),
    )];

    let converted = OpenAiCompatibleProvider::convert_messages_for_native(&input);
    let tool_calls = converted[0].tool_calls.as_ref().expect("tool_calls expected");
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id.as_deref(), Some("call_flat"));
    let function = tool_calls[0].function.as_ref().expect("function expected");
    assert_eq!(function.name.as_deref(), Some("file_read"));
    assert_eq!(function.arguments.as_deref(), Some(r#"{"path":"README.md"}"#));
    match converted[0].content.as_ref() {
        Some(NativeMessageContent::Text(text)) => assert_eq!(text, "checking"),
        other => panic!("expected text content, got {other:?}"),
    }
}

#[test]
fn convert_messages_for_native_maps_user_images_to_content_parts() {
    let input = vec![ChatMessage::user("describe this [IMAGE:data:image/png;base64,abcd==]")];

    let converted = OpenAiCompatibleProvider::convert_messages_for_native(&input);
    assert_eq!(converted.len(), 1);
    assert_eq!(converted[0].role, "user");
    match converted[0].content.as_ref() {
        Some(NativeMessageContent::Parts(parts)) => {
            assert_eq!(parts.len(), 2);
            match &parts[0] {
                NativeContentPart::Text { text } => assert_eq!(text, "describe this"),
                other => panic!("expected text content part, got {other:?}"),
            }
            match &parts[1] {
                NativeContentPart::ImageUrl { image_url } => {
                    assert_eq!(image_url.url, "data:image/png;base64,abcd==");
                }
                other => panic!("expected image content part, got {other:?}"),
            }
        }
        other => panic!("expected multipart content, got {other:?}"),
    }
}

#[test]
fn flatten_system_messages_merges_into_first_user() {
    let input = vec![
        ChatMessage::system("core policy"),
        ChatMessage::assistant("ack"),
        ChatMessage::system("delivery rules"),
        ChatMessage::user("hello"),
        ChatMessage::assistant("post-user"),
    ];

    let output = OpenAiCompatibleProvider::flatten_system_messages(&input);
    assert_eq!(output.len(), 3);
    assert_eq!(output[0].role, "assistant");
    assert_eq!(output[0].content, "ack");
    assert_eq!(output[1].role, "user");
    assert_eq!(output[1].content, "core policy\n\ndelivery rules\n\nhello");
    assert_eq!(output[2].role, "assistant");
    assert_eq!(output[2].content, "post-user");
    assert!(output.iter().all(|m| m.role != "system"));
}

#[test]
fn flatten_system_messages_inserts_user_when_missing() {
    let input = vec![ChatMessage::system("core policy"), ChatMessage::assistant("ack")];

    let output = OpenAiCompatibleProvider::flatten_system_messages(&input);
    assert_eq!(output.len(), 2);
    assert_eq!(output[0].role, "user");
    assert_eq!(output[0].content, "core policy");
    assert_eq!(output[1].role, "assistant");
    assert_eq!(output[1].content, "ack");
}

#[test]
fn streaming_history_request_preserves_full_message_history() {
    let provider = make_provider("kimi-code", "https://api.kimi.com/coding/v1", Some("test-key"));
    let messages = vec![
        ChatMessage::system("system policy"),
        ChatMessage::user("first user"),
        ChatMessage::assistant("first answer"),
        ChatMessage::user("second user"),
    ];

    let request = provider
        .build_streaming_history_request(&messages, "kimi-k2", 1.0, StreamOptions::new(true))
        .expect("test: streaming request builds");
    let value = serde_json::to_value(super::super::parameter_wire::request(
        "kimi-code",
        super::super::parameter_wire::Format::Compatible,
        &request.model,
        &request,
    ))
    .unwrap();
    let serialized_messages = value["messages"].as_array().unwrap();

    assert_eq!(value["model"], "kimi-k2");
    // This historical model ID is unverified. Use its explicit base
    // temperature; real declared Kimi clamp coverage is separate.
    assert_eq!(value["temperature"], 1.0);
    assert_eq!(value["stream"], true);
    assert_eq!(serialized_messages.len(), 4);
    assert_eq!(serialized_messages[0]["role"], "system");
    assert_eq!(serialized_messages[0]["content"], "system policy");
    assert_eq!(serialized_messages[1]["role"], "user");
    assert_eq!(serialized_messages[1]["content"], "first user");
    assert_eq!(serialized_messages[2]["role"], "assistant");
    assert_eq!(serialized_messages[2]["content"], "first answer");
    assert_eq!(serialized_messages[3]["role"], "user");
    assert_eq!(serialized_messages[3]["content"], "second user");
}

#[test]
fn streaming_history_request_includes_tools_when_provided() {
    let provider = make_provider("kimi-code", "https://api.kimi.com/coding/v1", Some("test-key"));
    let messages = vec![ChatMessage::user("inspect local system")];
    let tools = vec![crate::tools::ToolSpec {
        name: "shell".to_string(),
        description: "Execute terminal commands.".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "command": { "type": "string" }
            },
            "required": ["command"]
        }),
    }];

    let request = provider
        .build_streaming_history_request(&messages, "kimi-k2", 0.3, StreamOptions::new(true).with_tools(tools))
        .expect("test: streaming request builds");
    let value = serde_json::to_value(&request).unwrap();
    let tools = value["tools"].as_array().unwrap();

    assert_eq!(tools.len(), 1);
    assert_eq!(value["tool_choice"], "auto");
    assert_eq!(tools[0]["type"], "function");
    assert_eq!(tools[0]["function"]["name"], "shell");
    assert_eq!(tools[0]["function"]["parameters"]["required"][0], "command");
}

#[test]
fn streaming_history_request_omits_tools_when_none() {
    let provider = make_provider("kimi-code", "https://api.kimi.com/coding/v1", Some("test-key"));
    let messages = vec![ChatMessage::user("hello")];

    let request = provider
        .build_streaming_history_request(&messages, "kimi-k2", 0.3, StreamOptions::new(true))
        .expect("test: streaming request builds");
    let value = serde_json::to_value(&request).unwrap();

    assert!(value["tools"].is_null());
    assert!(value["tool_choice"].is_null());
}

#[test]
fn streaming_history_request_honors_merge_system_into_user() {
    let provider = OpenAiCompatibleProvider::new_merge_system_into_user(
        "minimax",
        "https://api.minimax.example/v1",
        Some("test-key"),
        AuthStyle::Bearer,
    );
    let messages = vec![ChatMessage::system("core policy"), ChatMessage::user("hello")];

    let request = provider
        .build_streaming_history_request(&messages, "abab", 0.7, StreamOptions::new(true))
        .expect("test: streaming request builds");
    let value = serde_json::to_value(&request).unwrap();
    let serialized_messages = value["messages"].as_array().unwrap();

    assert_eq!(serialized_messages.len(), 1);
    assert_eq!(serialized_messages[0]["role"], "user");
    assert_eq!(serialized_messages[0]["content"], "core policy\n\nhello");
}

#[test]
fn strip_think_tags_drops_unclosed_block_suffix() {
    let input = "visible<think>hidden";
    assert_eq!(strip_think_tags(input), "visible");
}

#[test]
fn native_tool_schema_unsupported_detection_is_precise() {
    assert!(OpenAiCompatibleProvider::is_native_tool_schema_unsupported(
        reqwest::StatusCode::BAD_REQUEST,
        "unknown parameter: tools"
    ));
    assert!(!OpenAiCompatibleProvider::is_native_tool_schema_unsupported(
        reqwest::StatusCode::UNAUTHORIZED,
        "unknown parameter: tools"
    ));
}

#[test]
fn prompt_guided_tool_fallback_injects_system_instruction() {
    let input = vec![ChatMessage::user("check status")];
    let tools = vec![crate::tools::ToolSpec {
        name: "shell_exec".to_string(),
        description: "Execute shell command".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "command": { "type": "string" }
            },
            "required": ["command"]
        }),
    }];

    let output = OpenAiCompatibleProvider::with_prompt_guided_tool_instructions(&input, Some(&tools));
    assert!(!output.is_empty());
    assert_eq!(output[0].role, "system");
    assert!(output[0].content.contains("Available Tools"));
    assert!(output[0].content.contains("shell_exec"));
}

#[tokio::test]
async fn warmup_without_key_is_noop() {
    let provider = make_provider("test", "https://example.com", None);
    let result = provider.warmup().await;
    assert!(result.is_ok());
}

// ══════════════════════════════════════════════════════════
// Native tool calling tests
// ══════════════════════════════════════════════════════════

#[test]
fn capabilities_reports_native_tool_calling() {
    let p = make_provider("test", "https://example.com", None);
    let caps = <OpenAiCompatibleProvider as Provider>::capabilities(&p);
    assert!(caps.native_tool_calling);
}

#[test]
fn tool_specs_convert_to_openai_format() {
    let specs = vec![crate::tools::ToolSpec {
        name: "shell".to_string(),
        description: "Run shell command".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {"command": {"type": "string"}},
            "required": ["command"]
        }),
    }];

    let tools = OpenAiCompatibleProvider::tool_specs_to_openai_format(&specs);
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["type"], "function");
    assert_eq!(tools[0]["function"]["name"], "shell");
    assert_eq!(tools[0]["function"]["description"], "Run shell command");
    assert_eq!(tools[0]["function"]["parameters"]["required"][0], "command");
}

#[test]
fn request_serializes_with_tools() {
    let tools = vec![serde_json::json!({
        "type": "function",
        "function": {
            "name": "get_weather",
            "description": "Get weather for a location",
            "parameters": {
                "type": "object",
                "properties": {
                    "location": {"type": "string"}
                }
            }
        }
    })];

    let req = ApiChatRequest {
        model: "test-model".to_string(),
        messages: vec![Message {
            role: "user".to_string(),
            content: "What is the weather?".to_string(),
        }],
        temperature: 0.7,
        stream: Some(false),
        tools: Some(tools),
        tool_choice: Some("auto".to_string()),
        stream_options: None,
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains("\"tools\""));
    assert!(json.contains("get_weather"));
    assert!(json.contains("\"tool_choice\":\"auto\""));
}

#[test]
fn response_with_tool_calls_deserializes() {
    let json = r#"{
            "choices": [{
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "type": "function",
                        "function": {
                            "name": "get_weather",
                            "arguments": "{\"location\":\"London\"}"
                        }
                    }]
                }
            }]
        }"#;

    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    let msg = &resp.choices[0].message;
    assert!(msg.content.is_none());
    let tool_calls = msg.tool_calls.as_ref().unwrap();
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(
        tool_calls[0].function.as_ref().unwrap().name.as_deref(),
        Some("get_weather")
    );
    assert_eq!(
        tool_calls[0].function.as_ref().unwrap().arguments.as_deref(),
        Some("{\"location\":\"London\"}")
    );
}

#[test]
fn response_with_multiple_tool_calls() {
    let json = r#"{
            "choices": [{
                "message": {
                    "content": "I'll check both.",
                    "tool_calls": [
                        {
                            "type": "function",
                            "function": {
                                "name": "get_weather",
                                "arguments": "{\"location\":\"London\"}"
                            }
                        },
                        {
                            "type": "function",
                            "function": {
                                "name": "get_time",
                                "arguments": "{\"timezone\":\"UTC\"}"
                            }
                        }
                    ]
                }
            }]
        }"#;

    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    let msg = &resp.choices[0].message;
    assert_eq!(msg.content.as_deref(), Some("I'll check both."));
    let tool_calls = msg.tool_calls.as_ref().unwrap();
    assert_eq!(tool_calls.len(), 2);
    assert_eq!(
        tool_calls[0].function.as_ref().unwrap().name.as_deref(),
        Some("get_weather")
    );
    assert_eq!(
        tool_calls[1].function.as_ref().unwrap().name.as_deref(),
        Some("get_time")
    );
}

#[tokio::test]
async fn chat_with_tools_fails_without_key() {
    let p = make_provider("TestProvider", "https://example.com", None);
    let messages = vec![ChatMessage {
        role: "user".to_string(),
        content: "hello".to_string(),
    }];
    let tools = vec![serde_json::json!({
        "type": "function",
        "function": {
            "name": "test_tool",
            "description": "A test tool",
            "parameters": {}
        }
    })];

    let result = p.chat_with_tools(&messages, &tools, "model", 0.7).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("TestProvider API key not set"));
}

#[test]
fn response_with_no_tool_calls_has_empty_vec() {
    let json = r#"{"choices":[{"message":{"content":"Just text, no tools."}}]}"#;
    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    let msg = &resp.choices[0].message;
    assert_eq!(msg.content.as_deref(), Some("Just text, no tools."));
    assert!(msg.tool_calls.is_none());
}

#[test]
fn flatten_system_messages_merges_into_first_user_and_removes_system_roles() {
    let messages = vec![
        ChatMessage::system("System A"),
        ChatMessage::assistant("Earlier assistant turn"),
        ChatMessage::system("System B"),
        ChatMessage::user("User turn"),
        ChatMessage::tool(r#"{"ok":true}"#),
    ];

    let flattened = OpenAiCompatibleProvider::flatten_system_messages(&messages);
    assert_eq!(flattened.len(), 3);
    assert_eq!(flattened[0].role, "assistant");
    assert_eq!(flattened[1].content, "System A\n\nSystem B\n\nUser turn".to_string());
    assert_eq!(flattened[1].role, "user");
    assert_eq!(flattened[2].role, "tool");
    assert!(!flattened.iter().any(|m| m.role == "system"));
}

#[test]
fn flatten_system_messages_inserts_synthetic_user_when_no_user_exists() {
    let messages = vec![
        ChatMessage::assistant("Assistant only"),
        ChatMessage::system("Synthetic system"),
    ];

    let flattened = OpenAiCompatibleProvider::flatten_system_messages(&messages);
    assert_eq!(flattened.len(), 2);
    assert_eq!(flattened[0].role, "user");
    assert_eq!(flattened[0].content, "Synthetic system");
    assert_eq!(flattened[1].role, "assistant");
}

#[test]
fn strip_think_tags_removes_multiple_blocks_with_surrounding_text() {
    let input = "Answer A <think>hidden 1</think> and B <think>hidden 2</think> done";
    let output = strip_think_tags(input);
    assert_eq!(output, "Answer A  and B  done");
}

#[test]
fn strip_think_tags_drops_tail_for_unclosed_block() {
    let input = "Visible<think>hidden tail";
    let output = strip_think_tags(input);
    assert_eq!(output, "Visible");
}

// ----------------------------------------------------------
// Reasoning vs visible-content separation tests
// ----------------------------------------------------------

#[test]
fn reasoning_kept_separate_when_content_empty() {
    // Reasoning models (Qwen3, GLM-4) return content: "" with reasoning_content populated.
    // The two streams MUST stay independent — never merged into visible_content.
    let json = r#"{"choices":[{"message":{"content":"","reasoning_content":"Thinking output here"}}]}"#;
    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    let msg = &resp.choices[0].message;
    assert_eq!(msg.visible_content(), "");
    assert_eq!(msg.reasoning().as_deref(), Some("Thinking output here"));
}

#[test]
fn reasoning_kept_separate_when_content_null() {
    let json = r#"{"choices":[{"message":{"content":null,"reasoning_content":"Fallback text"}}]}"#;
    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    let msg = &resp.choices[0].message;
    assert_eq!(msg.visible_content(), "");
    assert_eq!(msg.reasoning().as_deref(), Some("Fallback text"));
}

#[test]
fn reasoning_kept_separate_when_content_missing() {
    let json = r#"{"choices":[{"message":{"reasoning_content":"Only reasoning"}}]}"#;
    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    let msg = &resp.choices[0].message;
    assert_eq!(msg.visible_content(), "");
    assert_eq!(msg.reasoning().as_deref(), Some("Only reasoning"));
}

#[test]
fn visible_content_preferred_when_present_reasoning_still_exposed() {
    let json = r#"{"choices":[{"message":{"content":"Normal response","reasoning_content":"Sidebar"}}]}"#;
    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    let msg = &resp.choices[0].message;
    // visible_content returns just the visible bit.
    assert_eq!(msg.visible_content(), "Normal response");
    // reasoning() still exposes the sidebar for history reconstruction.
    assert_eq!(msg.reasoning().as_deref(), Some("Sidebar"));
}

#[test]
fn inline_think_tags_extracted_to_reasoning_not_visible() {
    // MiniMax-style: <think>...</think> embedded in content. The tag content
    // must be lifted into reasoning(), and visible_content must NOT contain it.
    let json = r#"{"choices":[{"message":{"content":"<think>secret</think>","reasoning_content":"Fallback text"}}]}"#;
    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    let msg = &resp.choices[0].message;
    assert_eq!(msg.visible_content(), "");
    assert_eq!(msg.visible_content_optional(), None);
    // reasoning() joins inline <think> body with dedicated reasoning_content.
    let reasoning = msg.reasoning().expect("test: reasoning must be present");
    assert!(
        reasoning.contains("secret"),
        "missing inline <think> body in reasoning: {reasoning}"
    );
    assert!(
        reasoning.contains("Fallback text"),
        "missing reasoning_content in reasoning: {reasoning}"
    );
}

#[test]
fn both_absent_returns_empty_visible_and_no_reasoning() {
    let json = r#"{"choices":[{"message":{}}]}"#;
    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    let msg = &resp.choices[0].message;
    assert_eq!(msg.visible_content(), "");
    assert!(msg.reasoning().is_none());
}

#[test]
fn reasoning_none_when_normal_model_response() {
    let json = r#"{"choices":[{"message":{"content":"Hello from Venice!"}}]}"#;
    let resp: ApiChatResponse = serde_json::from_str(json).unwrap();
    let msg = &resp.choices[0].message;
    assert!(msg.reasoning_content.is_none());
    assert_eq!(msg.visible_content(), "Hello from Venice!");
    assert!(msg.reasoning().is_none());
}

#[test]
fn extract_think_tags_returns_inline_reasoning_body() {
    let extracted = extract_think_tags("visible<think>hidden reasoning</think> after");
    assert_eq!(extracted.as_deref(), Some("hidden reasoning"));
}

#[test]
fn extract_think_tags_concats_multiple_blocks() {
    let extracted = extract_think_tags("a<think>one</think>b<think>two</think>c");
    assert_eq!(extracted.as_deref(), Some("one\ntwo"));
}

#[test]
fn extract_think_tags_returns_none_when_no_blocks() {
    assert!(extract_think_tags("no tags here").is_none());
}

// ----------------------------------------------------------
// SSE streaming reasoning_content fallback tests
// ----------------------------------------------------------

#[test]
fn parse_sse_line_with_content() {
    let line = r#"data: {"choices":[{"delta":{"content":"hello"}}]}"#;
    let result = parse_sse_line(line)
        .expect("test: parse should succeed")
        .expect("test: should produce delta");
    assert_eq!(result.content.as_deref(), Some("hello"));
    assert_eq!(result.reasoning, None);
}

#[test]
fn compatible_sse_line_parses_final_usage_chunk() {
    let line = r#"data: {"choices":[],"usage":{"prompt_tokens":21,"completion_tokens":8,"total_tokens":29}}"#;
    let event = parse_sse_line(line)
        .expect("test: parse should succeed")
        .expect("test: usage-only chunk should produce event");
    let usage = event.usage.expect("usage expected");

    assert_eq!(usage.source, crate::llm::route_decision::TokenUsageSource::Reported);
    assert_eq!(usage.prompt_tokens, Some(21));
    assert_eq!(usage.completion_tokens, Some(8));
    assert_eq!(usage.total_tokens, Some(29));
    assert!(event.content.is_none());
    assert!(event.tool_call_deltas.is_empty());
}

#[test]
fn compatible_malformed_usage_is_ignored_without_breaking_content() {
    let line = r#"data: {"choices":[{"delta":{"content":"still streams"}}],"usage":{"prompt_tokens":"bad","completion_tokens":8}}"#;
    let event = parse_sse_line(line)
        .expect("malformed usage fields should not fail SSE parsing")
        .expect("content event expected");

    assert_eq!(event.content.as_deref(), Some("still streams"));
    assert!(
        event.usage.is_none(),
        "partial/malformed usage must fall back to estimate outside the parser"
    );
}

#[test]
fn compatible_stream_options_rejection_statuses_retry_without_usage_request() {
    assert!(OpenAiCompatibleProvider::stream_options_retry_status(
        reqwest::StatusCode::BAD_REQUEST
    ));
    assert!(OpenAiCompatibleProvider::stream_options_retry_status(
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    ));
    assert!(OpenAiCompatibleProvider::stream_options_retry_status(
        reqwest::StatusCode::NOT_FOUND
    ));
    assert!(!OpenAiCompatibleProvider::stream_options_retry_status(
        reqwest::StatusCode::UNAUTHORIZED
    ));
    assert!(!OpenAiCompatibleProvider::stream_options_retry_status(
        reqwest::StatusCode::TOO_MANY_REQUESTS
    ));
}

#[test]
fn compatible_sse_without_usage_stays_estimated_fallback() {
    let line = r#"data: {"choices":[{"delta":{"content":"fallback estimate"}}]}"#;
    let event = parse_sse_line(line)
        .expect("test: parse should succeed")
        .expect("test: should produce content event");
    assert!(
        event.usage.is_none(),
        "content chunks must not fabricate reported usage"
    );

    let accumulator = crate::llm::route_decision::ProviderUsageAccumulator::new();
    let usage = accumulator.finish_or_estimate_completion_chars(event.content.as_deref().unwrap_or("").chars().count());
    assert_eq!(usage.source, crate::llm::route_decision::TokenUsageSource::Estimated);
    assert_eq!(usage.prompt_tokens, None);
    assert!(usage.completion_tokens.unwrap_or_default() > 0);
}

#[test]
fn parse_sse_line_with_reasoning_content_goes_to_reasoning_field_only() {
    let line = r#"data: {"choices":[{"delta":{"reasoning_content":"thinking..."}}]}"#;
    let result = parse_sse_line(line)
        .expect("test: parse should succeed")
        .expect("test: should produce delta");
    // Reasoning must NOT be merged into content: prevents thinking leaking into chat output.
    assert_eq!(result.content, None);
    assert_eq!(result.reasoning.as_deref(), Some("thinking..."));
}

#[test]
fn parse_sse_line_with_both_keeps_them_separate() {
    let line = r#"data: {"choices":[{"delta":{"content":"real answer","reasoning_content":"thinking..."}}]}"#;
    let result = parse_sse_line(line)
        .expect("test: parse should succeed")
        .expect("test: should produce delta");
    // Both fields should be surfaced independently — consumer chooses.
    assert_eq!(result.content.as_deref(), Some("real answer"));
    assert_eq!(result.reasoning.as_deref(), Some("thinking..."));
}

#[test]
fn parse_sse_line_with_empty_content_still_surfaces_reasoning_separately() {
    let line = r#"data: {"choices":[{"delta":{"content":"","reasoning_content":"thinking..."}}]}"#;
    let result = parse_sse_line(line)
        .expect("test: parse should succeed")
        .expect("test: should produce delta");
    // Empty content is treated as None, reasoning travels in its own field.
    assert_eq!(result.content, None);
    assert_eq!(result.reasoning.as_deref(), Some("thinking..."));
}

#[test]
fn parse_sse_line_done_sentinel() {
    let line = "data: [DONE]";
    let event = parse_sse_line(line)
        .expect("test: parse should succeed")
        .expect("test: [DONE] should produce a sentinel event");
    assert!(event.done_sentinel);
    assert!(event.content.is_none());
    assert!(event.reasoning.is_none());
    assert!(event.tool_call_deltas.is_empty());
    assert!(event.finish_reason.is_none());
}

#[test]
fn stream_chunk_reasoning_does_not_pollute_delta_text() {
    // Direct verification: building a reasoning_delta chunk leaves visible delta empty.
    let chunk = StreamChunk::reasoning_delta("internal monologue");
    assert!(
        chunk.delta.is_empty(),
        "visible delta must stay empty for reasoning-only chunk"
    );
    assert_eq!(chunk.reasoning.as_deref(), Some("internal monologue"));
    assert!(chunk.is_reasoning_only());
}

// ----------------------------------------------------------
// S3 T3-2-D: tool_calls SSE streaming (Cohere / Groq / Mistral
// share this parser via OpenAiCompatibleProvider).
// ----------------------------------------------------------

/// Mock SSE sequence for a single-tool call: open frame + 3 argument
/// fragments + terminal `finish_reason = "tool_calls"`. Verifies the
/// parser emits one leading `Streaming` open chunk (empty delta), one
/// `Streaming` chunk per argument fragment, and one terminal `Completed`
/// chunk carrying the concatenated JSON.
#[test]
fn test_compatible_tool_calls_streaming_emits_incremental_chunks() {
    let mut buf: Vec<ToolCallBuffer> = Vec::new();
    let mut emitted: Vec<ToolCallChunk> = Vec::new();

    // Frame 1: id + name, no arguments yet
    let frame1 = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_abc","type":"function","function":{"name":"search","arguments":""}}]}}]}"#;
    let event = parse_sse_line(frame1)
        .expect("frame1 parses")
        .expect("frame1 yields event");
    emitted.extend(apply_tool_call_deltas(&mut buf, event.tool_call_deltas).expect("test: in-range index"));

    // Frame 2-4: argument fragments. The fragments are the raw decoded
    // strings the parser will surface (each piece concatenates into
    // `{"q":"hello"}`). The on-the-wire JSON encodes the inner quotes as
    // `\"` — `serde_json::to_string` handles that for us.
    let fragments = [r#"{"q"#, r#"":"hello"#, r#""}"#];
    for fragment in fragments {
        let arguments_json = serde_json::to_string(fragment).expect("test: arg json encode");
        let line = format!(
            r#"data: {{"choices":[{{"delta":{{"tool_calls":[{{"index":0,"function":{{"arguments":{arguments_json}}}}}]}}}}]}}"#,
        );
        let ev = parse_sse_line(&line)
            .expect("fragment parses")
            .expect("fragment yields event");
        emitted.extend(apply_tool_call_deltas(&mut buf, ev.tool_call_deltas).expect("test: in-range index"));
    }

    // Frame 5: finish_reason flushes Completed
    let finish = r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#;
    let ev = parse_sse_line(finish)
        .expect("finish parses")
        .expect("finish yields event");
    assert!(ev.tool_call_deltas.is_empty());
    assert_eq!(ev.finish_reason.as_deref(), Some("tool_calls"));
    let completed = flush_tool_call_buffer(&buf);
    emitted.extend(completed);

    // Expect: 1 open Streaming + 3 fragment Streaming + 1 Completed = 5
    assert_eq!(emitted.len(), 5, "should emit 1 open + 3 fragments + 1 completed");

    // Leading open chunk: empty arguments_delta, Streaming status.
    assert_eq!(emitted[0].status, ToolCallChunkStatus::Streaming);
    assert_eq!(emitted[0].id, "call_abc");
    assert_eq!(emitted[0].name, "search");
    assert_eq!(emitted[0].arguments_delta.as_deref(), Some(""));
    assert_eq!(emitted[0].args, "");
    assert_eq!(emitted[0].index, 0);

    // Argument fragments
    assert_eq!(emitted[1].status, ToolCallChunkStatus::Streaming);
    assert_eq!(emitted[1].arguments_delta.as_deref(), Some(fragments[0]));
    assert_eq!(emitted[2].arguments_delta.as_deref(), Some(fragments[1]));
    assert_eq!(emitted[3].arguments_delta.as_deref(), Some(fragments[2]));

    // Terminal Completed chunk
    let last = &emitted[4];
    assert_eq!(last.status, ToolCallChunkStatus::Completed);
    assert_eq!(last.id, "call_abc");
    assert_eq!(last.name, "search");
    assert_eq!(last.index, 0);
    assert!(last.arguments_delta.is_none());
    // Concatenated arguments equal the join of all fragments.
    assert_eq!(last.args, r#"{"q":"hello"}"#);
}

/// Two concurrent tool calls (index 0 + 1) interleaving their argument
/// fragments across SSE frames. Verifies the index-keyed buffer keeps
/// them isolated and emits a separate `Completed` per index.
#[test]
fn test_compatible_tool_calls_concurrent_indices() {
    let mut buf: Vec<ToolCallBuffer> = Vec::new();
    let mut emitted: Vec<ToolCallChunk> = Vec::new();

    // Frame 1: open call #0 (search)
    let f1 = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_0","type":"function","function":{"name":"search","arguments":""}}]}}]}"#;
    let ev = parse_sse_line(f1).expect("ok").expect("event");
    emitted.extend(apply_tool_call_deltas(&mut buf, ev.tool_call_deltas).expect("test: in-range index"));

    // Frame 2: open call #1 (lookup) + fragment for #0 in same frame
    let f2 = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_1","type":"function","function":{"name":"lookup","arguments":""}},{"index":0,"function":{"arguments":"{\"q\":1}"}}]}}]}"#;
    let ev = parse_sse_line(f2).expect("ok").expect("event");
    emitted.extend(apply_tool_call_deltas(&mut buf, ev.tool_call_deltas).expect("test: in-range index"));

    // Frame 3: fragment for #1
    let f3 = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"{\"k\":2}"}}]}}]}"#;
    let ev = parse_sse_line(f3).expect("ok").expect("event");
    emitted.extend(apply_tool_call_deltas(&mut buf, ev.tool_call_deltas).expect("test: in-range index"));

    // Flush
    let finish = r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#;
    let ev = parse_sse_line(finish).expect("ok").expect("event");
    assert_eq!(ev.finish_reason.as_deref(), Some("tool_calls"));
    let completed = flush_tool_call_buffer(&buf);

    // Streaming emissions so far: open #0, open #1, fragment #0, fragment #1 = 4.
    assert_eq!(emitted.len(), 4);
    assert!(emitted.iter().all(|c| c.status == ToolCallChunkStatus::Streaming));

    // Indices preserved through interleaving.
    assert_eq!(emitted[0].index, 0);
    assert_eq!(emitted[0].name, "search");
    assert_eq!(emitted[1].index, 1);
    assert_eq!(emitted[1].name, "lookup");
    assert_eq!(emitted[2].index, 0);
    assert_eq!(emitted[2].arguments_delta.as_deref(), Some(r#"{"q":1}"#));
    assert_eq!(emitted[3].index, 1);
    assert_eq!(emitted[3].arguments_delta.as_deref(), Some(r#"{"k":2}"#));

    // Two terminal Completed chunks, one per index, with isolated args.
    assert_eq!(completed.len(), 2);
    assert_eq!(completed[0].index, 0);
    assert_eq!(completed[0].id, "call_0");
    assert_eq!(completed[0].name, "search");
    assert_eq!(completed[0].args, r#"{"q":1}"#);
    assert_eq!(completed[0].status, ToolCallChunkStatus::Completed);
    assert_eq!(completed[1].index, 1);
    assert_eq!(completed[1].id, "call_1");
    assert_eq!(completed[1].name, "lookup");
    assert_eq!(completed[1].args, r#"{"k":2}"#);
    assert_eq!(completed[1].status, ToolCallChunkStatus::Completed);
}

/// Regression: the previous SSE line splitter ran `buffer.drain(..=pos)`
/// followed by `buffer = buffer[pos+1..].to_string()`. After the drain the
/// buffer is already shortened to `len - (pos+1)`, so the re-slice was
/// indexing into a dangling range and would panic. The minimal trigger is
/// a buffer that contains exactly one byte — the newline terminator: after
/// `drain` the buffer is empty, and `buffer[1..]` is out of bounds.
///
/// This test replays that splitter contract directly (no provider, no I/O)
/// to guarantee the fix stays in place: drain alone is sufficient.
#[test]
fn test_compatible_sse_line_splitter_no_panic_on_lone_newline() {
    // Replay the exact splitter logic used in `stream_chat_with_system`.
    fn split_lines(buffer: &mut String) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(pos) = buffer.find('\n') {
            let line: String = buffer.drain(..=pos).collect();
            out.push(line);
        }
        out
    }

    // Case 1: lone newline — previously panicked because `buffer[1..]` on
    // an empty buffer is out of bounds.
    let mut b1 = String::from("\n");
    let lines = split_lines(&mut b1);
    assert_eq!(lines, vec!["\n".to_string()]);
    assert!(b1.is_empty(), "lone newline must fully drain the buffer");

    // Case 2: two complete lines back-to-back. The bug would corrupt the
    // remainder between iterations even when no panic was triggered.
    let mut b2 = String::from("a\nb\n");
    let lines = split_lines(&mut b2);
    assert_eq!(lines, vec!["a\n".to_string(), "b\n".to_string()]);
    assert!(b2.is_empty(), "two complete lines must fully drain");

    // Case 3: one complete line + partial remainder. The partial must be
    // preserved verbatim for the next chunk to concatenate.
    let mut b3 = String::from("first\npartial-without-newline");
    let lines = split_lines(&mut b3);
    assert_eq!(lines, vec!["first\n".to_string()]);
    assert_eq!(b3, "partial-without-newline");

    // Case 4: multi-byte UTF-8 right before the newline. `drain(..=pos)`
    // is byte-indexed; the splitter must remain panic-free even when the
    // last code point uses 3 bytes (e.g. `\u{20ac}`).
    let mut b4 = String::from("\u{20ac}\n\u{20ac}\n");
    let lines = split_lines(&mut b4);
    assert_eq!(lines, vec!["\u{20ac}\n".to_string(), "\u{20ac}\n".to_string()]);
    assert!(b4.is_empty(), "expected an empty value");
}

#[tokio::test]
async fn compatible_streaming_rejects_malformed_non_sse_success_body() {
    use axum::Router;
    use axum::routing::post;
    use tokio::net::TcpListener;

    async fn malformed() -> &'static str {
        "{not valid json"
    }

    let app = Router::new().route("/chat/completions", post(malformed));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("test: bind");
    let addr = listener.local_addr().expect("test: addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let provider = make_provider("custom", &format!("http://{addr}"), Some("test-key"));
    let messages = vec![ChatMessage::user("hi".to_string())];
    let mut stream = provider.stream_chat_with_history(&messages, "test-model", 0.0, StreamOptions::new(false));
    let first = stream.next().await.expect("chunk");
    let err = first.expect_err("malformed 200 response must not become empty success");
    let msg = err.to_string();
    assert!(msg.contains("Invalid SSE format"), "got: {msg}");
    assert!(msg.contains("incomplete trailing data"), "got: {msg}");
}

/// Defensive: a tool-call delta arriving with only `id` (no `name`) must
/// not emit any Streaming chunk until the name is observed. Mirrors
/// permissive parsing of out-of-order Cohere/Groq frames.
#[test]
fn test_compatible_tool_call_delta_without_name_holds_streaming_chunk() {
    let mut buf: Vec<ToolCallBuffer> = Vec::new();

    let line = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_x"}]}}]}"#;
    let ev = parse_sse_line(line).expect("ok").expect("event");
    let emitted = apply_tool_call_deltas(&mut buf, ev.tool_call_deltas).expect("test: in-range index");
    assert!(emitted.is_empty(), "no name => no streaming chunk yet");
    assert_eq!(buf.len(), 1);
    assert_eq!(buf[0].id, "call_x");
    assert!(buf[0].name.is_empty(), "expected an empty value");
    assert!(!buf[0].opened);

    // Now name arrives; expect the leading open chunk.
    let line2 = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"fetch"}}]}}]}"#;
    let ev2 = parse_sse_line(line2).expect("ok").expect("event");
    let emitted2 = apply_tool_call_deltas(&mut buf, ev2.tool_call_deltas).expect("test: in-range index");
    assert_eq!(emitted2.len(), 1);
    assert_eq!(emitted2[0].name, "fetch");
    assert_eq!(emitted2[0].id, "call_x");
    assert_eq!(emitted2[0].status, ToolCallChunkStatus::Streaming);
    assert_eq!(emitted2[0].arguments_delta.as_deref(), Some(""));
}

/// STREAM-f: loopback stub answering `/chat/completions` with `body` as SSE.
async fn compatible_stream_results(body: &'static str) -> Vec<StreamResult<StreamChunk>> {
    use axum::{Router, http::header, routing::post};
    use tokio::net::TcpListener;

    let app = Router::new().route(
        "/chat/completions",
        post(move || async move { ([(header::CONTENT_TYPE, "text/event-stream")], body) }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("test: bind");
    let addr = listener.local_addr().expect("test: addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let provider = make_provider("custom", &format!("http://{addr}"), Some("test-key"));
    let messages = vec![ChatMessage::user("write x".to_string())];
    let results = provider
        .stream_chat_with_history(&messages, "test-model", 0.0, StreamOptions::new(true))
        .collect()
        .await;
    server.abort();
    results
}

fn compatible_completed_calls(results: &[StreamResult<StreamChunk>]) -> Vec<&ToolCallChunk> {
    results
        .iter()
        .filter_map(|r| r.as_ref().ok())
        .flat_map(|c| c.tool_calls.iter())
        .filter(|c| c.status == ToolCallChunkStatus::Completed)
        .collect()
}

/// STREAM-f: a body cut in the middle of a call's arguments, with no
/// `[DONE]`, must fail the stream instead of flushing the half call.
#[tokio::test]
async fn compatible_stream_cut_mid_tool_arguments_ends_in_an_error() {
    let results = compatible_stream_results(concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_s1\",",
        "\"function\":{\"name\":\"fixture_write\",\"arguments\":\"{\\\"value\\\":\"}}]}}]}\n\n",
    ))
    .await;
    let error = results
        .last()
        .and_then(|r| r.as_ref().err())
        .expect("test: the stream must end in an error");
    assert!(matches!(error, StreamError::InvalidSse(_)), "got {error:?}");
    assert!(error.to_string().contains("[DONE]"), "got {error}");
    assert!(
        compatible_completed_calls(&results).is_empty(),
        "the half call must not be flushed"
    );
    assert!(!results.iter().filter_map(|r| r.as_ref().ok()).any(|c| c.is_final));
}

/// STREAM-f guard: an endpoint that omits `finish_reason` but ends the
/// stream properly with `[DONE]` still has its calls flushed.
#[tokio::test]
async fn compatible_stream_done_without_finish_reason_still_flushes_calls() {
    let results = compatible_stream_results(concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_s1\",",
        "\"function\":{\"name\":\"fixture_write\",\"arguments\":\"{\\\"value\\\":\\\"x\\\"}\"}}]}}]}\n\n",
        "data: [DONE]\n\n",
    ))
    .await;
    assert!(results.iter().all(Result::is_ok), "no error on a complete stream");
    let completed = compatible_completed_calls(&results);
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].args, r#"{"value":"x"}"#);
}

/// STREAM-g (F-2): `length` or `content_filter` while a call is buffered
/// means the call is unfinished, even when `[DONE]` follows; flushing it
/// would run a name-only call with `{}`.
#[tokio::test]
async fn compatible_stream_length_or_filter_with_a_buffered_call_ends_in_an_error() {
    for body in [
        concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_s1\",",
            "\"function\":{\"name\":\"fixture_write\",\"arguments\":\"\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
            "data: [DONE]\n\n",
        ),
        concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_s1\",",
            "\"function\":{\"name\":\"fixture_write\",\"arguments\":\"\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\n",
            "data: [DONE]\n\n",
        ),
    ] {
        let results = compatible_stream_results(body).await;
        let error = results
            .iter()
            .find_map(|r| r.as_ref().err())
            .expect("test: an unfinished call must fail the stream");
        assert!(matches!(error, StreamError::Provider(_)), "got {error:?}");
        assert!(
            compatible_completed_calls(&results).is_empty(),
            "the call must not be flushed"
        );
    }
}

/// COMPAT-STREAM (R-2): an in-stream `{"error":…}` object is a stream error,
/// even when `[DONE]` follows. It used to parse as an empty chunk, and the
/// defensive end-of-stream flush then ran the name-only call with `{}`.
#[tokio::test]
async fn compatible_stream_error_object_mid_call_ends_in_a_provider_error() {
    let results = compatible_stream_results(concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_s1\",",
        "\"function\":{\"name\":\"fixture_write\",\"arguments\":\"\"}}]}}]}\n\n",
        "data: {\"error\":{\"message\":\"The server is overloaded\",\"type\":\"server_error\"}}\n\n",
        "data: [DONE]\n\n",
    ))
    .await;
    let error = results
        .iter()
        .find_map(|r| r.as_ref().err())
        .expect("test: the upstream error must surface");
    assert!(matches!(error, StreamError::Provider(_)), "got {error:?}");
    let message = error.to_string();
    assert!(message.contains("server_error"), "got {message}");
    assert!(message.contains("The server is overloaded"), "got {message}");
    assert!(
        compatible_completed_calls(&results).is_empty(),
        "the call must not be flushed"
    );
}

/// COMPAT-STREAM (R-2): a call that got its name but no argument bytes, then
/// `finish_reason: stop` and `[DONE]`, must not be flushed as `{}`. Mirrors
/// the direct OpenAI rule.
#[tokio::test]
async fn compatible_stream_stop_with_a_name_only_call_ends_in_an_error() {
    let results = compatible_stream_results(concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_s1\",",
        "\"function\":{\"name\":\"fixture_write\",\"arguments\":\"\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ))
    .await;
    let error = results
        .iter()
        .find_map(|r| r.as_ref().err())
        .expect("test: a name-only call ended by stop must fail the stream");
    assert!(error.to_string().contains("incomplete"), "got {error}");
    assert!(
        compatible_completed_calls(&results).is_empty(),
        "expected an empty value"
    );
}

/// Guard: a complete call ended by `stop` (a server quirk) still runs.
#[tokio::test]
async fn compatible_stream_stop_with_a_complete_call_still_flushes_it() {
    let results = compatible_stream_results(concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_s1\",",
        "\"function\":{\"name\":\"fixture_write\",\"arguments\":\"{\\\"value\\\":\\\"x\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    ))
    .await;
    assert!(results.iter().all(Result::is_ok));
    let completed = compatible_completed_calls(&results);
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].args, r#"{"value":"x"}"#);
}

/// COMPAT-STREAM: the server-controlled tool-call index sizes the buffer,
/// so an index past the cap ends the stream instead of allocating up to it.
#[tokio::test]
async fn compatible_stream_rejects_an_out_of_range_tool_call_index() {
    let results = compatible_stream_results(concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1000,\"id\":\"call_far\",",
        "\"function\":{\"name\":\"fixture_write\",\"arguments\":\"{}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    ))
    .await;
    let error = results
        .iter()
        .find_map(|r| r.as_ref().err())
        .expect("test: an out-of-range index must end the stream");
    assert!(matches!(error, StreamError::InvalidSse(_)), "got {error:?}");
    assert!(error.to_string().contains("1000"), "got {error}");
    assert!(
        compatible_completed_calls(&results).is_empty(),
        "expected an empty value"
    );
}

/// COMPAT-STREAM: once the consumer drops the stream, the background task
/// lets go of the connection instead of waiting on a silent server.
#[tokio::test]
async fn compatible_stream_releases_the_connection_when_the_consumer_goes_away() {
    let (base, released, server) =
        crate::providers::reliable::stream_release_probe::spawn_silent_after_first_record_stub(
            "/chat/completions",
            "data: {\"choices\":[{\"delta\":{\"content\":\"hel\"}}]}\n\n",
        )
        .await;
    let provider = make_provider("custom", &base, Some("test-key"));
    let messages = vec![ChatMessage::user("hi".to_string())];
    let mut stream = provider.stream_chat_with_history(&messages, "test-model", 0.0, StreamOptions::new(true));
    let first = stream.next().await.expect("test: first chunk");
    assert_eq!(first.expect("test: first chunk is ok").delta, "hel");
    drop(stream);
    let was_released = crate::providers::reliable::stream_release_probe::wait_released(&released).await;
    server.abort();
    assert!(
        was_released,
        "the provider task must close the connection once nobody reads the stream"
    );
}

/// COMPATf (N-1): a name-only call with no `finish_reason`, then `[DONE]`,
/// must fail the stream, alone or next to a complete call. The defensive
/// flush used to run it as `{}`. Parity with direct OpenAI.
#[tokio::test]
async fn compatible_stream_done_without_finish_reason_refuses_a_name_only_call() {
    for body in [
        concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_s1\",",
            "\"function\":{\"name\":\"fixture_write\",\"arguments\":\"\"}}]}}]}\n\n",
            "data: [DONE]\n\n",
        ),
        concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[",
            "{\"index\":0,\"id\":\"call_ok\",\"function\":{\"name\":\"fixture_write\",\"arguments\":\"{\\\"value\\\":\\\"x\\\"}\"}},",
            "{\"index\":1,\"id\":\"call_s1\",\"function\":{\"name\":\"fixture_write\",\"arguments\":\"\"}}",
            "]}}]}\n\n",
            "data: [DONE]\n\n",
        ),
    ] {
        let results = compatible_stream_results(body).await;
        let error = results
            .iter()
            .find_map(|r| r.as_ref().err())
            .expect("test: a name-only call without finish_reason must fail the stream");
        assert!(error.to_string().contains("incomplete"), "got {error}");
        assert!(
            compatible_completed_calls(&results).is_empty(),
            "no call may be flushed"
        );
    }
}
