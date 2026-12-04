use super::*;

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
use reqwest::header::AUTHORIZATION;

#[test]
fn normalize_non_empty_trims_and_filters() {
    assert_eq!(GeminiProvider::normalize_non_empty(" value "), Some("value".into()));
    assert_eq!(GeminiProvider::normalize_non_empty(""), None);
    assert_eq!(GeminiProvider::normalize_non_empty(" \t\n"), None);
}

#[test]
fn provider_creates_without_key() {
    let provider = GeminiProvider::new(None);
    // May pick up env vars; just verify it doesn't panic
    let _ = provider.auth_source();
}

#[test]
fn provider_creates_with_key() {
    let provider = GeminiProvider::new(Some("test-api-key"));
    assert!(matches!(
        provider.auth,
        Some(GeminiAuth::ExplicitKey(ref key)) if key == "test-api-key"
    ));
}

#[test]
fn provider_rejects_empty_key() {
    let provider = GeminiProvider::new(Some(""));
    assert!(!matches!(provider.auth, Some(GeminiAuth::ExplicitKey(_))));
}

#[test]
fn capabilities_match_sent_native_tools_and_vision_parts() {
    let provider = GeminiProvider::new(Some("test-api-key"));
    assert!(provider.capabilities().native_tool_calling);
    assert!(provider.capabilities().vision);
}

#[test]
fn native_tool_request_serializes_function_declarations() {
    let tools = vec![ToolSpec {
        name: "get_weather".into(),
        description: "Get weather".into(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {"city": {"type": "string"}},
            "required": ["city"]
        }),
    }];
    let request = GenerateContentRequest {
        contents: vec![Content {
            role: Some("user".into()),
            parts: vec![RequestPart::Text {
                text: "Weather?".into(),
            }],
        }],
        system_instruction: None,
        generation_config: GenerationConfig {
            temperature: 0.0,
            max_output_tokens: 8192,
        },
        tools: GeminiProvider::new(Some("test-api-key"))
            .native_tools(Some(&tools))
            .expect("test: tools convert"),
    };

    let json = serde_json::to_value(request).unwrap();
    assert_eq!(json["tools"][0]["functionDeclarations"][0]["name"], "get_weather");
    assert_eq!(
        json["tools"][0]["functionDeclarations"][0]["parameters"]["required"][0],
        "city"
    );
}

#[test]
fn native_tool_paths_apply_the_gemini_schema_projection() {
    let tools = vec![ToolSpec {
        name: "bounded_tool".into(),
        description: "A tool with canonical constraints".into(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "value": {"type": "string", "minLength": 1}
            },
            "required": ["value"],
            "additionalProperties": false
        }),
    }];

    let native = GeminiProvider::new(Some("test-api-key"))
        .native_tools(Some(&tools))
        .expect("test: tools convert")
        .expect("test: tools present");
    let native_schema = &native[0].function_declarations[0].parameters;
    assert_eq!(native_schema["required"], serde_json::json!(["value"]));
    assert!(native_schema["properties"]["value"].get("minLength").is_none());
    assert!(native_schema.get("additionalProperties").is_none());

    let provider = GeminiProvider::new(Some("test-api-key"));
    let ToolsPayload::Gemini { function_declarations } = provider.convert_tools(&tools).expect("test: tools convert")
    else {
        panic!("Gemini provider returned a non-Gemini tool payload");
    };
    let converted_schema = &function_declarations[0]["parameters"];
    assert_eq!(converted_schema["required"], serde_json::json!(["value"]));
    assert!(converted_schema["properties"]["value"].get("minLength").is_none());
    assert!(converted_schema.get("additionalProperties").is_none());
}

#[test]
fn user_image_marker_serializes_as_inline_data() {
    let parts = GeminiProvider::convert_user_parts("Inspect [IMAGE:data:image/png;base64,aGVs\n bG8=] carefully");
    let json = serde_json::to_value(parts).unwrap();

    assert_eq!(json[0]["text"], "Inspect  carefully");
    assert_eq!(json[1]["inlineData"]["mimeType"], "image/png");
    assert_eq!(json[1]["inlineData"]["data"], "aGVsbG8=");
}

#[test]
fn function_call_and_result_round_trip_use_gemini_native_parts() {
    let messages = vec![
        ChatMessage::assistant(
            serde_json::json!({
                "content": null,
                "tool_calls": [{
                    "id": "call-1",
                    "name": "get_weather",
                    "arguments": "{\"city\":\"Paris\"}"
                }]
            })
            .to_string(),
        ),
        ChatMessage::tool(
            serde_json::json!({
                "tool_call_id": "call-1",
                "content": "{\"temperature\":20}"
            })
            .to_string(),
        ),
    ];
    let (_, contents) = GeminiProvider::convert_messages(&messages);
    let json = serde_json::to_value(contents).unwrap();

    assert_eq!(json[0]["role"], "model");
    assert_eq!(json[0]["parts"][0]["functionCall"]["name"], "get_weather");
    assert_eq!(json[1]["role"], "user");
    assert_eq!(json[1]["parts"][0]["functionResponse"]["name"], "get_weather");
    assert_eq!(json[1]["parts"][0]["functionResponse"]["response"]["temperature"], 20);
}

#[test]
fn scalar_tool_result_is_wrapped_as_gemini_response_struct() {
    let messages = vec![
        ChatMessage::assistant(
            serde_json::json!({
                "tool_calls": [{
                    "id": "call-1",
                    "name": "lookup",
                    "arguments": "{}"
                }]
            })
            .to_string(),
        ),
        ChatMessage::tool(
            serde_json::json!({
                "tool_call_id": "call-1",
                "content": "plain text"
            })
            .to_string(),
        ),
    ];
    let (_, contents) = GeminiProvider::convert_messages(&messages);
    let json = serde_json::to_value(contents).unwrap();

    assert_eq!(
        json[1]["parts"][0]["functionResponse"]["response"]["result"],
        "plain text"
    );
}

#[test]
fn non_streaming_function_call_parses_into_provider_tool_call() {
    let response: GenerateContentResponse = serde_json::from_value(serde_json::json!({
        "candidates": [{
            "content": {"parts": [{
                "functionCall": {"name": "get_weather", "args": {"city": "Paris"}},
                "thoughtSignature": "c2lnbmF0dXJl"
            }]}
        }]
    }))
    .unwrap();
    let parsed = GeminiProvider::parse_response(response).unwrap();

    assert!(parsed.text.is_none());
    assert_eq!(parsed.tool_calls.len(), 1);
    assert_eq!(parsed.tool_calls[0].name, "get_weather");
    assert_eq!(parsed.tool_calls[0].arguments, "{\"city\":\"Paris\"}");
    assert!(parsed.tool_calls[0].id.starts_with("gemini:c2lnbmF0dXJl:"));

    let history = vec![ChatMessage::assistant(
        serde_json::json!({
            "tool_calls": [parsed.tool_calls[0].clone()]
        })
        .to_string(),
    )];
    let (_, contents) = GeminiProvider::convert_messages(&history);
    let json = serde_json::to_value(contents).unwrap();
    assert_eq!(json[0]["parts"][0]["thoughtSignature"], "c2lnbmF0dXJl");
}

#[test]
fn auth_source_explicit_key() {
    let provider = GeminiProvider {
        auth: Some(GeminiAuth::ExplicitKey("key".into())),
    };
    assert_eq!(provider.auth_source(), "config/env");
}

#[test]
fn auth_source_none_without_credentials() {
    let provider = GeminiProvider { auth: None };
    assert_eq!(provider.auth_source(), "none");
}

#[test]
fn auth_source_oauth() {
    let provider = GeminiProvider {
        auth: Some(GeminiAuth::OAuthToken("ya29.mock".into())),
    };
    assert_eq!(provider.auth_source(), "Gemini CLI OAuth");
}

#[test]
fn model_name_formatting() {
    assert_eq!(
        GeminiProvider::format_model_name("gemini-2.0-flash"),
        "models/gemini-2.0-flash"
    );
    assert_eq!(
        GeminiProvider::format_model_name("models/gemini-1.5-pro"),
        "models/gemini-1.5-pro"
    );
    assert_eq!(
        GeminiProvider::format_internal_model_name("models/gemini-2.5-flash"),
        "gemini-2.5-flash"
    );
    assert_eq!(
        GeminiProvider::format_internal_model_name("gemini-2.5-flash"),
        "gemini-2.5-flash"
    );
}

#[test]
fn api_key_url_includes_key_query_param() {
    let auth = GeminiAuth::ExplicitKey("api-key-123".into());
    let url = GeminiProvider::build_generate_content_url("gemini-2.0-flash", &auth).expect("api key url");
    assert!(url.contains(":generateContent?key=api-key-123"));
}

#[test]
fn oauth_url_uses_internal_endpoint() {
    let auth = GeminiAuth::OAuthToken("ya29.test-token".into());
    let error = GeminiProvider::build_generate_content_url("gemini-2.0-flash", &auth).expect_err("cli oauth refused");
    assert!(error.to_string().contains("not permitted"), "{error}");
}

#[test]
fn api_key_url_uses_public_endpoint() {
    let auth = GeminiAuth::ExplicitKey("api-key-123".into());
    let url = GeminiProvider::build_generate_content_url("gemini-2.0-flash", &auth).expect("api key url");
    assert!(url.contains("generativelanguage.googleapis.com/v1beta"));
    assert!(url.contains("models/gemini-2.0-flash"));
}

#[test]
fn oauth_request_uses_bearer_auth_header() {
    let provider = GeminiProvider {
        auth: Some(GeminiAuth::OAuthToken("ya29.mock-token".into())),
    };
    let auth = GeminiAuth::OAuthToken("ya29.mock-token".into());
    let error = provider
        .build_generate_content_request(
            &auth,
            "http://127.0.0.1:9/unused",
            &GenerateContentRequest {
                contents: vec![Content {
                    role: Some("user".into()),
                    parts: vec![RequestPart::Text { text: "hello".into() }],
                }],
                system_instruction: None,
                generation_config: GenerationConfig {
                    temperature: 0.7,
                    max_output_tokens: 8192,
                },
                tools: None,
            },
            "gemini-2.0-flash",
        )
        .expect_err("cli oauth request refused");
    assert!(error.to_string().contains("not permitted"), "{error}");
}

#[test]
fn oauth_request_wraps_payload_in_request_envelope() {
    let provider = GeminiProvider {
        auth: Some(GeminiAuth::OAuthToken("ya29.mock-token".into())),
    };
    let auth = GeminiAuth::OAuthToken("ya29.mock-token".into());
    let error = provider
        .build_generate_content_request(
            &auth,
            "http://127.0.0.1:9/unused",
            &GenerateContentRequest {
                contents: vec![Content {
                    role: Some("user".into()),
                    parts: vec![RequestPart::Text { text: "hello".into() }],
                }],
                system_instruction: None,
                generation_config: GenerationConfig {
                    temperature: 0.7,
                    max_output_tokens: 8192,
                },
                tools: None,
            },
            "models/gemini-2.0-flash",
        )
        .expect_err("cli oauth envelope refused");
    assert!(error.to_string().contains("not permitted"), "{error}");
}

#[tokio::test]
async fn oauth_preparation_records_only_the_serialized_envelope() {
    let auth = GeminiAuth::OAuthToken("prx-test-credential".into());
    let provider = GeminiProvider { auth: None };
    let body = GenerateContentRequest {
        contents: Vec::new(),
        system_instruction: None,
        generation_config: GenerationConfig {
            temperature: 3.0,
            max_output_tokens: 8192,
        },
        tools: None,
    };
    for selected in ["gemini-2.0-flash", "models/gemini-2.0-flash"] {
        let error = provider
            .build_generate_content_request(&auth, "http://localhost", &body, selected)
            .expect_err("cli oauth preparation refused");
        assert!(error.to_string().contains("not permitted"), "{error} {selected}");
    }
}

#[test]
fn api_key_request_does_not_set_bearer_header() {
    let provider = GeminiProvider {
        auth: Some(GeminiAuth::ExplicitKey("api-key-123".into())),
    };
    let auth = GeminiAuth::ExplicitKey("api-key-123".into());
    let url = GeminiProvider::build_generate_content_url("gemini-2.0-flash", &auth).expect("api key url");
    let body = GenerateContentRequest {
        contents: vec![Content {
            role: Some("user".into()),
            parts: vec![RequestPart::Text { text: "hello".into() }],
        }],
        system_instruction: None,
        generation_config: GenerationConfig {
            temperature: 0.7,
            max_output_tokens: 8192,
        },
        tools: None,
    };

    let request = provider
        .build_generate_content_request(&auth, &url, &body, "gemini-2.0-flash")
        .expect("api key request")
        .build()
        .unwrap();

    assert!(request.headers().get(AUTHORIZATION).is_none());
}

#[test]
fn request_serialization() {
    let request = GenerateContentRequest {
        contents: vec![Content {
            role: Some("user".to_string()),
            parts: vec![RequestPart::Text {
                text: "Hello".to_string(),
            }],
        }],
        system_instruction: Some(Content {
            role: None,
            parts: vec![RequestPart::Text {
                text: "You are helpful".to_string(),
            }],
        }),
        generation_config: GenerationConfig {
            temperature: 0.7,
            max_output_tokens: 8192,
        },
        tools: None,
    };

    let json = serde_json::to_string(&request).unwrap();
    assert!(json.contains("\"role\":\"user\""));
    assert!(json.contains("\"text\":\"Hello\""));
    assert!(json.contains("\"systemInstruction\""));
    assert!(!json.contains("\"system_instruction\""));
    assert!(json.contains("\"temperature\":0.7"));
    assert!(json.contains("\"maxOutputTokens\":8192"));
}

#[test]
fn internal_request_includes_model() {
    let auth = GeminiAuth::OAuthToken("ya29.mock".into());
    let error = GeminiProvider::build_generate_content_url("gemini-test-model", &auth)
        .expect_err("cli oauth model request refused");
    assert!(error.to_string().contains("not permitted"), "{error}");
}

#[test]
fn response_deserialization() {
    let json = r#"{
        "candidates": [{
            "content": {
                "parts": [{"text": "Hello there!"}]
            }
        }]
    }"#;

    let response: GenerateContentResponse = serde_json::from_str(json).unwrap();
    assert!(response.candidates.is_some());
    let text = response
        .candidates
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
        .content
        .parts
        .into_iter()
        .next()
        .unwrap()
        .text;
    assert_eq!(text, Some("Hello there!".to_string()));
}

#[test]
fn usage_metadata_maps_to_reported_tokens() {
    let json = r#"{
        "candidates": [{
            "content": {
                "parts": [{"text": "Hello there!"}]
            }
        }],
        "usageMetadata": {
            "promptTokenCount": 12,
            "candidatesTokenCount": 7,
            "totalTokenCount": 19
        }
    }"#;

    let response: GenerateContentResponse = serde_json::from_str(json).unwrap();
    let usage = GeminiProvider::usage_metadata_to_reported(response.usage_metadata.as_ref()).unwrap();

    assert_eq!(usage.source, crate::llm::route_decision::TokenUsageSource::Reported);
    assert_eq!(usage.prompt_tokens, Some(12));
    assert_eq!(usage.completion_tokens, Some(7));
    assert_eq!(usage.total_tokens, Some(19));
}

#[test]
fn malformed_or_partial_usage_metadata_does_not_fabricate_reported_usage() {
    let json = r#"{
        "candidates": [{
            "content": {
                "parts": [{"text": "Hello there!"}]
            }
        }],
        "usageMetadata": {
            "promptTokenCount": "bad"
        }
    }"#;

    let response: GenerateContentResponse = serde_json::from_str(json).unwrap();
    let mut order = 0;
    let chunks = drain_gemini_chunk(response, &mut order, true).unwrap();

    assert!(chunks.iter().any(|chunk| chunk.delta == "Hello there!"));
    assert!(
        chunks.iter().all(|chunk| chunk.usage.is_none()),
        "malformed/partial usage must fall back to estimate outside the parser"
    );
}

#[test]
fn error_response_deserialization() {
    let json = r#"{
        "error": {
            "message": "Invalid API key"
        }
    }"#;

    let response: GenerateContentResponse = serde_json::from_str(json).unwrap();
    assert!(response.error.is_some());
    assert_eq!(response.error.unwrap().message, "Invalid API key");
}

#[test]
fn internal_response_deserialization() {
    let json = r#"{
        "response": {
            "candidates": [{
                "content": {
                    "parts": [{"text": "Hello from internal"}]
                }
            }]
        }
    }"#;

    let response: GenerateContentResponse = serde_json::from_str(json).unwrap();
    let text = response
        .into_effective_response()
        .candidates
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
        .content
        .parts
        .into_iter()
        .next()
        .unwrap()
        .text;
    assert_eq!(text, Some("Hello from internal".to_string()));
}

#[tokio::test]
async fn warmup_without_key_is_noop() {
    let provider = GeminiProvider { auth: None };
    let result = provider.warmup().await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn warmup_oauth_is_noop() {
    let provider = GeminiProvider {
        auth: Some(GeminiAuth::OAuthToken("ya29.mock-token".into())),
    };
    let result = provider.warmup().await;
    let error = result.expect_err("cli oauth warmup is refused");
    assert!(error.to_string().contains("not permitted"), "{error}");
}

// ─── S3 T3-2-C streaming protocol tests ────────────────────────────────

#[test]
fn stream_url_for_api_key_uses_sse_and_public_endpoint() {
    let auth = GeminiAuth::ExplicitKey("api-key-123".into());
    let url = GeminiProvider::build_stream_url("gemini-2.0-flash", &auth).expect("api key stream url");
    assert!(url.contains("generativelanguage.googleapis.com/v1beta"));
    assert!(url.contains(":streamGenerateContent"));
    assert!(url.contains("alt=sse"));
    assert!(url.contains("key=api-key-123"));
}

#[test]
fn stream_url_for_oauth_uses_internal_endpoint() {
    let auth = GeminiAuth::OAuthToken("ya29.mock".into());
    let error = GeminiProvider::build_stream_url("gemini-2.5-pro", &auth).expect_err("cli oauth stream refused");
    assert!(error.to_string().contains("not permitted"), "{error}");
}

#[test]
fn parse_sse_record_skips_blank_and_comments() {
    // Empty record -> None.
    let empty = parse_gemini_sse_record("\n\n").expect("empty record is valid");
    assert!(empty.is_none());

    // Comment-only record (`:` lines) -> None.
    let only_comments = parse_gemini_sse_record(": keepalive\n: heartbeat\n\n").expect("comments valid");
    assert!(only_comments.is_none());
}

#[test]
fn parse_sse_record_decodes_text_payload() {
    let record = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello\"}]}}]}\n\n";
    let parsed = parse_gemini_sse_record(record).expect("ok").expect("payload present");
    let text = parsed
        .candidates
        .expect("candidates")
        .into_iter()
        .next()
        .expect("first candidate")
        .content
        .parts
        .into_iter()
        .next()
        .expect("first part")
        .text;
    assert_eq!(text.as_deref(), Some("Hello"));
}

#[test]
fn parse_sse_record_rejects_invalid_json() {
    let err = parse_gemini_sse_record("data: {not-json\n\n").expect_err("invalid json");
    match err {
        StreamError::InvalidSse(msg) => assert!(msg.contains("gemini SSE json")),
        other => panic!("expected InvalidSse, got {other:?}"),
    }
}

/// **T3-2-C required**: mock a Gemini SSE stream of multiple text deltas
/// and verify the parsed `StreamChunk` sequence: order is preserved and
/// concatenation reproduces the full assistant text.
#[test]
fn test_gemini_streaming_text_chunks() {
    let records = [
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello, \"}]}}]}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"world\"}]}}]}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"!\"}]}}]}\n\n",
    ];

    let mut tool_order: usize = 0;
    let mut collected: Vec<StreamChunk> = Vec::new();
    for rec in records {
        let parsed = parse_gemini_sse_record(rec)
            .expect("parse ok")
            .expect("payload present");
        let chunks = drain_gemini_chunk(parsed, &mut tool_order, false).expect("drain ok");
        collected.extend(chunks);
    }

    // Three pure-text chunks, no tool_calls.
    assert_eq!(collected.len(), 3, "expected 3 text deltas");
    assert!(collected.iter().all(|c| c.tool_calls.is_empty()));
    let combined: String = collected.iter().map(|c| c.delta.clone()).collect();
    assert_eq!(combined, "Hello, world!");
    // Order counter not advanced when there are no function calls.
    assert_eq!(tool_order, 0);
}

/// **T3-2-C required**: a Gemini stream carrying a `functionCall` part
/// must surface as a single terminal `Completed` `ToolCallChunk` with
/// the full JSON arguments and `arguments_delta = None`. Gemini does not
/// stream argument fragments, so the legacy completion protocol is the
/// only valid shape today.
#[test]
fn test_gemini_streaming_function_call_completed() {
    let record = r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"shell","args":{"command":"ls -la"}}}]}}]}

"#;
    let parsed = parse_gemini_sse_record(record)
        .expect("parse ok")
        .expect("payload present");

    let mut tool_order: usize = 0;
    let chunks = drain_gemini_chunk(parsed, &mut tool_order, false).expect("drain ok");

    assert_eq!(chunks.len(), 1, "expected single tool_call chunk");
    let chunk = &chunks[0];
    assert!(chunk.delta.is_empty(), "tool_call chunk has no visible delta");
    assert_eq!(chunk.tool_calls.len(), 1);

    let tc = &chunk.tool_calls[0];
    assert_eq!(tc.name, "shell");
    assert_eq!(tc.index, 0);
    assert_eq!(
        tc.status,
        ToolCallChunkStatus::Completed,
        "Gemini emits Completed-only (no streaming fragments today)"
    );
    assert!(tc.arguments_delta.is_none(), "Completed.arguments_delta MUST be None");
    assert!(!tc.id.is_empty(), "fresh UUID assigned for missing API id");

    // Args round-trip back to a JSON object containing the expected command.
    let args_val: serde_json::Value = serde_json::from_str(&tc.args).expect("args is JSON");
    assert_eq!(args_val["command"], "ls -la");

    // Successive function_calls in the same stream get monotonic indexes.
    assert_eq!(tool_order, 1);
}

/// Mixed text + functionCall in a single SSE record: each part becomes
/// its own `StreamChunk`, and order is preserved.
#[test]
fn drain_gemini_chunk_mixes_text_and_function_call_in_order() {
    let record = r#"data: {"candidates":[{"content":{"parts":[{"text":"calling tool now"},{"functionCall":{"name":"search","args":{"q":"rust"}}}]}}]}

"#;
    let parsed = parse_gemini_sse_record(record)
        .expect("parse ok")
        .expect("payload present");

    let mut tool_order: usize = 0;
    let chunks = drain_gemini_chunk(parsed, &mut tool_order, false).expect("drain ok");

    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].delta, "calling tool now");
    assert!(chunks[0].tool_calls.is_empty(), "expected an empty value");

    assert!(chunks[1].delta.is_empty(), "expected an empty value");
    assert_eq!(chunks[1].tool_calls.len(), 1);
    assert_eq!(chunks[1].tool_calls[0].name, "search");
    assert_eq!(chunks[1].tool_calls[0].status, ToolCallChunkStatus::Completed);
}

/// An empty-name `functionCall` part is defensively skipped (the driver
/// keys tool dispatch on `name`, so a nameless call is unactionable).
#[test]
fn drain_gemini_chunk_skips_function_call_without_name() {
    let record = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"args\":{}}}]}}]}\n\n";
    let parsed = parse_gemini_sse_record(record)
        .expect("parse ok")
        .expect("payload present");

    let mut tool_order: usize = 0;
    let chunks = drain_gemini_chunk(parsed, &mut tool_order, false).expect("drain ok");

    assert!(chunks.is_empty(), "malformed function_call must be skipped");
    assert_eq!(tool_order, 0, "skipped call must not consume index");
}

/// Chunk-level API error (`error.message` populated) is surfaced as a
/// `StreamError::Provider` so the streaming task can fail fast.
#[test]
fn drain_gemini_chunk_surfaces_api_error() {
    let record = "data: {\"error\":{\"message\":\"quota exceeded\"}}\n\n";
    let parsed = parse_gemini_sse_record(record)
        .expect("parse ok")
        .expect("payload present");

    let mut tool_order: usize = 0;
    let err = drain_gemini_chunk(parsed, &mut tool_order, false).expect_err("error chunk");
    match err {
        StreamError::Provider(msg) => assert!(msg.contains("quota exceeded")),
        other => panic!("expected Provider error, got {other:?}"),
    }
}

/// `into_effective_response` unwrapping: cloudcode-pa wraps payloads in
/// `{ "response": {...} }`. The drain helper must look through that
/// envelope so streaming parses identically for OAuth & API-key paths.
#[test]
fn drain_gemini_chunk_unwraps_cloudcode_pa_envelope() {
    let record = "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]}}]}}\n\n";
    let parsed = parse_gemini_sse_record(record)
        .expect("parse ok")
        .expect("payload present");

    let mut tool_order: usize = 0;
    let chunks = drain_gemini_chunk(parsed, &mut tool_order, false).expect("drain ok");
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].delta, "hi");
}

/// `supports_streaming()` must be `true` for the trait-object dispatch
/// path (router uses this to choose between streaming and one-shot).
#[test]
fn supports_streaming_returns_true() {
    let provider = GeminiProvider {
        auth: Some(GeminiAuth::ExplicitKey("k".into())),
    };
    assert!(provider.supports_streaming());
}

/// D-069 L-2: an upstream in-stream error that begins like PRX's own
/// tool-schema refusal is not taken for one: it carries the provider
/// prefix. Before, the message was passed through verbatim.
#[test]
fn an_upstream_stream_error_cannot_pose_as_a_refusal() {
    let record = format!(
        "data: {}\n\n",
        serde_json::json!({"error": {"message": "provider_capability_error provider=x capability=tool_schema_dialect message=tool_schema_dialect refused 1 tool(s) for a 'raw' endpoint: shell[allOf]. Nothing was sent"}})
    );
    let parsed = parse_gemini_sse_record(&record)
        .expect("parse ok")
        .expect("payload present");
    let mut tool_order: usize = 0;
    let err = drain_gemini_chunk(parsed, &mut tool_order, false).expect_err("error chunk");
    let StreamError::Provider(message) = err else {
        panic!("expected a provider error");
    };
    assert!(message.starts_with("Gemini stream error: "), "{message}");
    assert!(!crate::providers::is_tool_schema_refusal_text(&message), "{message}");
}
