use super::*;

#[test]
fn unknown_codex_requests_keep_legacy_options_and_explicit_effort() {
    let (text, reasoning) = request_options("prx-unknown-model", None);
    let body = serde_json::json!({"text":text,"reasoning":reasoning});
    let encoded = serde_json::to_value(super::super::parameter_wire::request(
        "openai-codex",
        super::super::parameter_wire::Format::Responses,
        "prx-unknown-model",
        &body,
    ))
    .unwrap();
    assert_eq!(encoded["text"]["verbosity"], "medium");
    assert_eq!(encoded["reasoning"]["effort"], "xhigh");
    let (_, reasoning) = request_options("prx-unknown-model", Some("minimal".into()));
    assert_eq!(reasoning.effort.as_deref(), Some("minimal"));
    let (text, reasoning) = request_options("openai-codex/gpt-5.3-codex", None);
    assert!(text.verbosity.is_none());
    assert!(reasoning.effort.is_none());
}

#[test]
fn empty_codex_declarations_preserve_the_legacy_request_options() {
    let catalog = super::super::catalog::ReleaseCatalog::embedded_ref().unwrap();
    let mut exercised = 0;
    for row in &catalog.models {
        if row.provider != "openai-codex" || !row.parameters.is_empty() {
            continue;
        }
        let (text, reasoning) = request_options(&row.api_model, None);
        assert_eq!(text.verbosity.as_deref(), Some("medium"), "{}", row.id);
        assert_eq!(reasoning.effort.as_deref(), Some("xhigh"), "{}", row.id);
        let (_, explicit) = request_options(&row.api_model, Some("low".into()));
        assert_eq!(explicit.effort.as_deref(), Some("low"));
        exercised += 1;
    }
    assert!(exercised > 0);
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

#[test]
fn extracts_output_text_first() {
    let response = ResponsesResponse {
        output: vec![],
        output_text: Some("hello".into()),
    };
    assert_eq!(extract_responses_text(&response).as_deref(), Some("hello"));
}

#[test]
fn extracts_nested_output_text() {
    let response = ResponsesResponse {
        output: vec![ResponsesOutputItem::Message {
            content: vec![ResponsesContent {
                kind: Some("output_text".into()),
                text: Some("nested".into()),
            }],
        }],
        output_text: None,
    };
    assert_eq!(extract_responses_text(&response).as_deref(), Some("nested"));
}

#[test]
fn default_state_dir_is_non_empty() {
    let path = default_openprx_dir();
    assert!(!path.as_os_str().is_empty());
}

#[test]
fn resolve_instructions_uses_default_when_missing() {
    assert_eq!(resolve_instructions(None), DEFAULT_CODEX_INSTRUCTIONS.to_string());
}

#[test]
fn resolve_instructions_uses_default_when_blank() {
    assert_eq!(
        resolve_instructions(Some("   ")),
        DEFAULT_CODEX_INSTRUCTIONS.to_string()
    );
}

#[test]
fn resolve_instructions_uses_system_prompt_when_present() {
    assert_eq!(resolve_instructions(Some("Be strict")), "Be strict".to_string());
}

#[test]
fn clamp_reasoning_effort_adjusts_known_models() {
    fn clamp_reasoning_effort(model: &str, effort: &str) -> String {
        let body = serde_json::json!({"reasoning":{"effort":effort}});
        let request = super::super::parameter_wire::request(
            "openai-codex",
            super::super::parameter_wire::Format::Responses,
            model,
            &body,
        );
        serde_json::to_value(request).expect("test: resolved request")["reasoning"]["effort"]
            .as_str()
            .expect("test: effort")
            .to_owned()
    }

    assert_eq!(clamp_reasoning_effort("gpt-5.3-codex", "minimal"), "low".to_string());
    assert_eq!(clamp_reasoning_effort("gpt-5.1", "xhigh"), "high".to_string());
    assert_eq!(
        clamp_reasoning_effort("gpt-5.1-codex-mini", "low"),
        "medium".to_string()
    );
    assert_eq!(
        clamp_reasoning_effort("gpt-5.1-codex-mini", "xhigh"),
        "high".to_string()
    );
    assert_eq!(clamp_reasoning_effort("gpt-5.3-codex", "xhigh"), "xhigh".to_string());
    assert_eq!(
        clamp_reasoning_effort("prx-unknown-model", "minimal"),
        "minimal".to_string()
    );
    let body = serde_json::json!({"reasoning":{"effort":"xhigh"}});
    let request = super::super::parameter_wire::request(
        "custom:https://example.com",
        super::super::parameter_wire::Format::Responses,
        "gpt-5.1",
        &body,
    );
    assert_eq!(serde_json::to_value(request).unwrap()["reasoning"]["effort"], "xhigh");
}

#[test]
fn parse_sse_text_reads_output_text_delta() {
    let payload = r#"data: {"type":"response.created","response":{"id":"resp_123"}}

data: {"type":"response.output_text.delta","delta":"Hello"}
data: {"type":"response.output_text.delta","delta":" world"}
data: {"type":"response.completed","response":{"output_text":"Hello world"}}
data: [DONE]
"#;

    let response = parse_sse_text(payload).unwrap().unwrap();
    assert_eq!(response.output_text.as_deref(), Some("Hello world"));
}

#[test]
fn parse_sse_text_falls_back_to_completed_response() {
    let payload = r#"data: {"type":"response.completed","response":{"output_text":"Done"}}
data: [DONE]
"#;

    let response = parse_sse_text(payload).unwrap().unwrap();
    assert_eq!(response.output_text.as_deref(), Some("Done"));
}

#[test]
fn build_responses_input_maps_content_types_by_role() {
    let messages = vec![
        ChatMessage {
            role: "system".into(),
            content: "You are helpful.".into(),
        },
        ChatMessage {
            role: "user".into(),
            content: "Hi".into(),
        },
        ChatMessage {
            role: "assistant".into(),
            content: "Hello!".into(),
        },
        ChatMessage {
            role: "user".into(),
            content: "Thanks".into(),
        },
    ];
    let (instructions, input) = build_responses_input(&messages);
    assert_eq!(instructions, "You are helpful.");
    assert_eq!(input.len(), 3);

    let json: Vec<Value> = input.iter().map(|item| serde_json::to_value(item).unwrap()).collect();
    assert_eq!(json[0]["role"], "user");
    assert_eq!(json[0]["content"][0]["type"], "input_text");
    assert_eq!(json[1]["role"], "assistant");
    assert_eq!(json[1]["content"][0]["type"], "output_text");
    assert_eq!(json[2]["role"], "user");
    assert_eq!(json[2]["content"][0]["type"], "input_text");
}

#[test]
fn build_responses_input_uses_default_instructions_without_system() {
    let messages = vec![ChatMessage {
        role: "user".into(),
        content: "Hello".into(),
    }];
    let (instructions, input) = build_responses_input(&messages);
    assert_eq!(instructions, DEFAULT_CODEX_INSTRUCTIONS);
    assert_eq!(input.len(), 1);
}

#[test]
fn build_responses_input_ignores_unknown_roles() {
    let messages = vec![
        ChatMessage {
            role: "custom_unknown".into(),
            content: "ignored".into(),
        },
        ChatMessage {
            role: "tool".into(),
            content: "unstructured-without-call-id".into(),
        },
        ChatMessage {
            role: "user".into(),
            content: "Go".into(),
        },
    ];
    let (instructions, input) = build_responses_input(&messages);
    assert_eq!(instructions, DEFAULT_CODEX_INSTRUCTIONS);
    assert_eq!(input.len(), 1);
    let json = serde_json::to_value(&input[0]).unwrap();
    assert_eq!(json["role"], "user");
}

#[test]
fn build_responses_input_serializes_assistant_tool_calls_and_tool_outputs() {
    let messages = vec![
        ChatMessage {
            role: "user".into(),
            content: "Check branch".into(),
        },
        ChatMessage {
            role: "assistant".into(),
            content: serde_json::json!({
                "content": "Checking now.",
                "tool_calls": [
                    {
                        "id": "call_abc",
                        "name": "email.execute",
                        "arguments": "{\"cmd\":\"git status\"}"
                    }
                ]
            })
            .to_string(),
        },
        ChatMessage {
            role: "tool".into(),
            content: serde_json::json!({
                "tool_call_id": "call_abc",
                "content": "On branch next"
            })
            .to_string(),
        },
    ];

    let (_instructions, input) = build_responses_input(&messages);
    let json: Vec<Value> = input.iter().map(|item| serde_json::to_value(item).unwrap()).collect();
    assert_eq!(json.len(), 4);
    assert_eq!(json[0]["role"], "user");
    assert_eq!(json[1]["role"], "assistant");
    assert_eq!(json[1]["content"][0]["text"], "Checking now.");
    assert_eq!(json[2]["type"], "function_call");
    assert_eq!(json[2]["call_id"], "call_abc");
    assert_eq!(json[2]["name"], "email_execute");
    assert_eq!(json[2]["arguments"], "{\"cmd\":\"git status\"}");
    assert_eq!(json[3]["type"], "function_call_output");
    assert_eq!(json[3]["call_id"], "call_abc");
    assert_eq!(json[3]["output"], "On branch next");
}

#[test]
fn decode_payload_malformed_json_returns_structured_error() {
    let err = decode_responses_payload("{not-json", Some("application/json"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("provider_response_parse_error"));
    assert!(err.contains("kind=malformed_json"));
}

#[test]
fn decode_payload_unexpected_content_type_still_parses_json() {
    let body = r#"{"output_text":"hello"}"#;
    let response = decode_responses_payload(body, Some("text/plain")).unwrap();
    assert_eq!(response.output_text.as_deref(), Some("hello"));
}

#[test]
fn decode_payload_fallback_error_does_not_leak_protocol_labels() {
    let body = r#"data: {"type":"response.output_text.delta","delta":""}
data: {"type":"response.completed","response":{"output":[]}}
data: [DONE]
"#;
    let err = decode_responses_payload(body, Some("text/event-stream"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("provider_response_parse_error"));
    assert!(!err.contains("response.output_text.delta"));
}

#[test]
fn detects_terminal_response_event_without_done_marker() {
    let body = r#"data: {"type":"response.output_text.delta","delta":"partial"}
data: {"type":"response.completed","response":{"output_text":"final"}}
"#;
    assert!(contains_terminal_response_event(body));
    assert!(!contains_done_event(body));
}

#[test]
fn parse_sse_text_extracts_function_call_output_item() {
    let payload = r#"event: response.output_item.done
data: {"type":"response.output_item.done","item":{"type":"function_call","call_id":"call_123","name":"list_files","arguments":"{\"path\":\".\"}"}}

data: [DONE]
"#;

    let response = parse_sse_text(payload).unwrap().unwrap();
    let tool_calls = extract_tool_calls(&response, &HashMap::new());
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id, "call_123");
    assert_eq!(tool_calls[0].name, "list_files");
    assert_eq!(tool_calls[0].arguments, "{\"path\":\".\"}");
}

#[tokio::test]
async fn stream_block_emits_text_reasoning_tool_and_final_chunks() {
    let block = r#"data: {"type":"response.output_text.delta","delta":"Hello"}
data: {"type":"response.reasoning_summary_text.delta","delta":"thinking"}
data: {"type":"response.output_item.done","item":{"type":"function_call","call_id":"call_123","name":"email_execute","arguments":"{\"to\":\"x@example.com\"}"}}
data: {"type":"response.completed","response":{"output_text":"Hello"}}
"#;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(10);
    let mut saw_delta = false;
    let mut mapping = HashMap::new();
    mapping.insert("email_execute".to_string(), "email.execute".to_string());

    let done = process_responses_stream_block(block, &tx, &mut saw_delta, false, &mapping).await;
    drop(tx);

    assert!(done);
    assert!(saw_delta);
    let text = rx.recv().await.unwrap().unwrap();
    assert_eq!(text.delta, "Hello");

    let reasoning = rx.recv().await.unwrap().unwrap();
    assert_eq!(reasoning.reasoning.as_deref(), Some("thinking"));

    let tool = rx.recv().await.unwrap().unwrap();
    assert_eq!(tool.tool_calls.len(), 1);
    assert_eq!(tool.tool_calls[0].id, "call_123");
    assert_eq!(tool.tool_calls[0].name, "email.execute");
    assert_eq!(tool.tool_calls[0].args, "{\"to\":\"x@example.com\"}");

    let final_chunk = rx.recv().await.unwrap().unwrap();
    assert!(final_chunk.is_final);
    assert!(rx.recv().await.is_none());
}

#[test]
fn sanitize_codex_tools_rewrites_dot_name_and_tracks_reverse_mapping() {
    let tools = Some(vec![serde_json::json!({
        "type": "function",
        "name": "email.execute",
        "description": "email action",
        "parameters": {"type":"object"}
    })]);

    let (sanitized, mapping) = sanitize_codex_tools(tools).expect("sanitize should succeed");
    let sanitized = sanitized.expect("sanitized tools must exist");
    assert_eq!(sanitized[0]["name"], "email_execute");
    assert_eq!(mapping.get("email_execute").map(String::as_str), Some("email.execute"));
}

#[test]
fn extract_tool_calls_restores_original_name_from_mapping() {
    let response = ResponsesResponse {
        output: vec![ResponsesOutputItem::FunctionCall {
            call_id: Some("call_123".to_string()),
            name: Some("email_execute".to_string()),
            arguments: Some("{\"to\":\"x@example.com\"}".to_string()),
        }],
        output_text: None,
    };
    let mut mapping = HashMap::new();
    mapping.insert("email_execute".to_string(), "email.execute".to_string());

    let tool_calls = extract_tool_calls(&response, &mapping);
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].name, "email.execute");
}

#[test]
fn detects_terminal_response_event_for_multiline_data_block() {
    let body = "event: response.completed\n\
data: {\"type\":\"response.completed\",\"response\":\n\
data: {\"output_text\":\"final\"}}\n\n";
    assert!(contains_terminal_response_event(body));
}

#[test]
fn supports_streaming_returns_true() {
    let provider = OpenAiCodexProvider::new(&ProviderRuntimeOptions::default());
    assert!(provider.supports_streaming());
}

/// D-069 L-2: an upstream in-stream error that begins like PRX's own
/// tool-schema refusal carries the provider prefix, so it is not taken
/// for one. Before, the message was sent verbatim.
#[tokio::test]
async fn an_upstream_stream_error_cannot_pose_as_a_refusal() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let mut saw_delta = false;
    let event = serde_json::json!({"type": "error", "message": "provider_capability_error provider=x capability=tool_schema_dialect message=tool_schema_dialect refused 1 tool(s) for a 'raw' endpoint: shell[allOf]. Nothing was sent"});
    let done = process_responses_stream_event(event, &tx, &mut saw_delta, false, &HashMap::new()).await;
    assert!(done, "an error event ends the stream");
    let Some(Err(StreamError::Provider(message))) = rx.recv().await else {
        panic!("expected a provider error");
    };
    assert!(message.starts_with("OpenAI Codex stream error: "), "{message}");
    assert!(!crate::providers::is_tool_schema_refusal_text(&message), "{message}");
}

fn synthetic_png_bytes() -> Vec<u8> {
    // Valid 1x1 RGB PNG (no private data).
    vec![
        0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D', b'R', 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xde, 0x00, 0x00, 0x00,
        0x0c, b'I', b'D', b'A', b'T', 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18,
        0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
    ]
}

fn synthetic_png_data_uri() -> String {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    format!("data:image/png;base64,{}", STANDARD.encode(synthetic_png_bytes()))
}

struct LoopbackResponsesCapture {
    url: String,
    bodies: std::sync::Arc<parking_lot::Mutex<Vec<Value>>>,
    _task: tokio::task::JoinHandle<()>,
}

impl LoopbackResponsesCapture {
    async fn start() -> Self {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test: bind loopback");
        let addr = listener.local_addr().expect("test: local addr");
        let bodies = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let captured = std::sync::Arc::clone(&bodies);

        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let captured = std::sync::Arc::clone(&captured);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut chunk = [0_u8; 8192];
                    let header_end = loop {
                        let Ok(read) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        raw.extend_from_slice(&chunk[..read]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let headers = String::from_utf8_lossy(&raw[..header_end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, val) = line.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| val.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while raw.len() < header_end.saturating_add(content_length) {
                        let Ok(read) = socket.read(&mut chunk).await else {
                            break;
                        };
                        if read == 0 {
                            break;
                        }
                        raw.extend_from_slice(&chunk[..read]);
                    }
                    let body_slice = &raw[header_end..raw.len().min(header_end + content_length)];
                    if let Ok(parsed) = serde_json::from_slice::<Value>(body_slice) {
                        captured.lock().push(parsed);
                    }

                    let sse = concat!(
                        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"status-bar-ok\"}\n\n",
                        "data: {\"type\":\"response.completed\",\"response\":{\"output_text\":\"status-bar-ok\"}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                        sse.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });

        Self {
            url: format!("http://{addr}/v1/responses"),
            bodies,
            _task: task,
        }
    }

    fn take_bodies(&self) -> Vec<Value> {
        std::mem::take(&mut *self.bodies.lock())
    }
}

fn test_codex_provider(state_dir: &std::path::Path, url: &str) -> OpenAiCodexProvider {
    let auth = AuthService::new(state_dir, false);
    auth.store_openai_siwc_tokens(
        "default",
        crate::auth::profiles::TokenSet {
            access_token: "test-local-codex-token".into(),
            refresh_token: Some("test-local-refresh".into()),
            id_token: Some("test-local-id".into()),
            expires_at: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
            token_type: Some("Bearer".into()),
            scope: None,
        },
        Some("acct_test".into()),
        "oaiapp_test",
        true,
    )
    .expect("test: store local SIWC profile");

    let options = ProviderRuntimeOptions {
        openprx_dir: Some(state_dir.to_path_buf()),
        secrets_encrypt: false,
        ..ProviderRuntimeOptions::default()
    };
    OpenAiCodexProvider::new(&options).with_responses_url_for_test(url)
}

fn assert_user_content_has_clean_text_and_input_image(user_item: &Value, expected_text: &str, expected_data_uri: &str) {
    assert_eq!(user_item["role"], "user");
    let parts = user_item["content"].as_array().expect("test: content array");
    assert_eq!(parts.len(), 2, "expected input_text + input_image parts");
    assert_eq!(parts[0]["type"], "input_text");
    let actual_text = parts[0]["text"].as_str().expect("test: input_text string");
    assert_eq!(actual_text, expected_text);
    assert!(
        !actual_text.contains("[IMAGE:"),
        "no [IMAGE: marker text may leak into input_text"
    );
    assert_eq!(parts[1]["type"], "input_image");
    assert_eq!(
        parts[1]["image_url"].as_str(),
        Some(expected_data_uri),
        "input_image must carry image_url as a direct string"
    );
}

#[tokio::test]
async fn all_five_codex_entry_points_serialize_image_markers_as_input_image_over_loopback_http() {
    let server = LoopbackResponsesCapture::start().await;
    let state = tempfile::tempdir().expect("test: state dir");
    let provider = test_codex_provider(state.path(), &server.url);
    let data_uri = synthetic_png_data_uri();
    let prompt_with_marker = format!("[Image #1 clipboard 1x1] Inspect bottom bar\n\n[IMAGE:{data_uri}]");
    let expected_text = "[Image #1 clipboard 1x1] Inspect bottom bar";

    // 1. chat
    let messages = vec![
        ChatMessage::system("You are helpful."),
        ChatMessage::user(prompt_with_marker.clone()),
    ];
    let resp = provider
        .chat(
            ProviderChatRequest {
                messages: &messages,
                tools: None,
            },
            "openai-codex/gpt-6.2-sol",
            0.0,
        )
        .await
        .expect("test: chat");
    assert_eq!(resp.text.as_deref(), Some("status-bar-ok"));

    // 2. chat_with_history
    let text = provider
        .chat_with_history(&messages, "openai-codex/gpt-6.2-sol", 0.0)
        .await
        .expect("test: chat_with_history");
    assert_eq!(text, "status-bar-ok");

    // 3. chat_with_system
    let text = provider
        .chat_with_system(
            Some("You are helpful."),
            &prompt_with_marker,
            "openai-codex/gpt-6.2-sol",
            0.0,
        )
        .await
        .expect("test: chat_with_system");
    assert_eq!(text, "status-bar-ok");

    // 4. stream_chat_with_history
    let chunks: Vec<_> = provider
        .stream_chat_with_history(&messages, "openai-codex/gpt-6.2-sol", 0.0, StreamOptions::default())
        .collect()
        .await;
    assert!(
        chunks
            .iter()
            .any(|c| c.as_ref().is_ok_and(|chunk| chunk.delta == "status-bar-ok"))
    );

    // 5. stream_chat_with_system
    let chunks: Vec<_> = provider
        .stream_chat_with_system(
            Some("You are helpful."),
            &prompt_with_marker,
            "openai-codex/gpt-6.2-sol",
            0.0,
            StreamOptions::default(),
        )
        .collect()
        .await;
    assert!(
        chunks
            .iter()
            .any(|c| c.as_ref().is_ok_and(|chunk| chunk.delta == "status-bar-ok"))
    );

    let captured = server.take_bodies();
    assert_eq!(captured.len(), 5, "all five calls must hit loopback /v1/responses");
    for body in &captured {
        assert_eq!(body["model"], "gpt-6.2-sol");
        let input = body["input"].as_array().expect("test: input array");
        assert_eq!(input.len(), 1);
        assert_user_content_has_clean_text_and_input_image(&input[0], expected_text, &data_uri);
    }
}

#[tokio::test]
async fn chat_attachments_and_resumed_multi_turn_history_serialize_input_image_across_personal_and_external_workdir() {
    let server = LoopbackResponsesCapture::start().await;
    let state = tempfile::tempdir().expect("test: state dir");
    let personal_workspace = state.path().join("workspace");
    std::fs::create_dir_all(&personal_workspace).expect("test: personal workspace");
    let external_workdir = tempfile::tempdir().expect("test: external workdir");

    // Simulate clipboard attachment stored under <state_dir>/chat-attachments/<run_id>/<uuid>-clipboard.png
    let attachments_root = state.path().join("chat-attachments");
    crate::media::MediaArtifactOwner::register_trusted_attachment_root(&attachments_root);
    let run_dir = attachments_root.join("20261208T200000Z-54040");
    std::fs::create_dir_all(&run_dir).expect("test: run dir");
    let stored_png = run_dir.join("00000000-0000-4000-8000-000000000001-clipboard.png");
    std::fs::write(&stored_png, synthetic_png_bytes()).expect("test: write synthetic png");
    let expected_data_uri = synthetic_png_data_uri();

    // Simulated persisted user turn (as saved by ChatSession and reloaded on /resume)
    let turn1_user = format!(
        "[Image #1 clipboard 1718x256] [IMAGE:{}] What is on the bottom status bar?",
        stored_png.display()
    );
    let sanitized_turn1_user = crate::chat::sanitize::sanitize_user_message_for_persistence(&turn1_user);
    assert_eq!(sanitized_turn1_user, turn1_user);

    let resumed_history = vec![
        ChatMessage::system("You are helpful."),
        ChatMessage::user(sanitized_turn1_user),
        ChatMessage::assistant("The status bar shows Ready."),
        ChatMessage::user("And what is on the right side?"),
    ];

    let artifacts = crate::media::MediaArtifactOwner::for_workspace(&personal_workspace);
    let provider = test_codex_provider(state.path(), &server.url);

    // Case A: Personal workspace (default Full autonomy)
    let prepared_personal = crate::tools::effective_autonomy::scope(
        crate::security::AutonomyLevel::Full,
        crate::multimodal::prepare_messages_for_provider(
            &resumed_history,
            &crate::config::MultimodalConfig::default(),
            artifacts.as_ref(),
        ),
    )
    .await
    .expect("test: prepare in personal workspace");
    assert!(prepared_personal.contains_images);

    // Case B: External project runtime.workdir under ReadOnly clamp (untrusted external project)
    let external_call_ctx = std::sync::Arc::new(crate::context::call::TurnCallContext {
        identity: crate::context::call::CallIdentity {
            owner_id: "local".into(),
            session_key: "s1".into(),
            run_id: "r1".into(),
            agent_id: None,
            surface: crate::tools::capability::turn_state::TurnSurfaceKind::Interactive,
            channel: "terminal".into(),
            task_id: None,
        },
        authority: crate::context::call::CallAuthority {
            level: crate::security::AutonomyLevel::ReadOnly,
            reason: crate::context::call::LevelReason::ServicePolicy,
        },
        place: crate::context::call::CallPlace {
            workspace_root: personal_workspace.clone(),
            working_dir: external_workdir.path().to_path_buf(),
        },
        model: crate::context::call::CallModel {
            provider: "openai-codex".into(),
            model: "gpt-6.2-sol".into(),
            window_tokens: 200_000,
            can_call_tools: true,
        },
        catalog_generation: crate::tools::capability::contract::CatalogGeneration([0_u8; 32]),
        memory_partition: None,
    });
    let prepared_external = crate::context::call::scope(
        Some(external_call_ctx.clone()),
        crate::multimodal::prepare_messages_for_provider(
            &resumed_history,
            &crate::config::MultimodalConfig::default(),
            artifacts.as_ref(),
        ),
    )
    .await
    .expect("test: prepare chat-attachments from external ReadOnly workdir");
    assert!(prepared_external.contains_images);

    let reply = provider
        .chat(
            ProviderChatRequest {
                messages: &prepared_external.messages,
                tools: None,
            },
            "gpt-6.2-sol",
            0.0,
        )
        .await
        .expect("test: send multi-turn resumed history");
    assert_eq!(reply.text.as_deref(), Some("status-bar-ok"));

    let bodies = server.take_bodies();
    assert_eq!(bodies.len(), 1);
    let input = bodies[0]["input"].as_array().expect("test: input array");
    assert_eq!(input.len(), 3, "turn1 user, turn1 assistant, turn2 follow-up user");
    assert_user_content_has_clean_text_and_input_image(
        &input[0],
        "[Image #1 clipboard 1718x256]  What is on the bottom status bar?",
        &expected_data_uri,
    );
    assert_eq!(input[1]["role"], "assistant");
    assert_eq!(input[1]["content"][0]["type"], "output_text");
    assert_eq!(input[1]["content"][0]["text"], "The status bar shows Ready.");
    assert_eq!(input[2]["role"], "user");
    assert_eq!(input[2]["content"].as_array().map(Vec::len), Some(1));
    assert_eq!(input[2]["content"][0]["type"], "input_text");
    assert_eq!(input[2]["content"][0]["text"], "And what is on the right side?");

    // Case C: If the stored attachment was manually deleted later, resumed follow-up degrades gracefully
    std::fs::remove_file(&stored_png).expect("test: evict stored png");
    let prepared_after_eviction = crate::context::call::scope(
        Some(external_call_ctx),
        crate::multimodal::prepare_messages_for_provider(
            &resumed_history,
            &crate::config::MultimodalConfig::default(),
            artifacts.as_ref(),
        ),
    )
    .await
    .expect("test: evicted attachment must not brick resumed session");
    assert!(!prepared_after_eviction.contains_images);
    assert!(
        !prepared_after_eviction.messages[1].content.contains("[IMAGE:"),
        "dead marker is stripped rather than sent as raw path text"
    );
}
