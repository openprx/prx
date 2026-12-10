//! Unit tests for the Ollama `/api/chat` provider adapter and wire translation.

#![allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::OllamaProvider;
use super::client::STREAM_DECODER_LABEL;
use super::wire::{
    InboundFunctionTarget, InboundToolInvocation, NdjsonStreamFrame, SyncChatReply, WireTurnMessage, encode_history,
    into_structured_chat_response, reported_usage_from_counts, serialize_calls_for_text_loop, unwrap_invocation_target,
};
use crate::llm::route_decision::TokenUsageSource;
use crate::providers::traits::{ChatMessage, Provider};
use crate::providers::utf8_stream::SseTextDecoder;
use std::net::SocketAddr;
use std::time::Duration;

fn sample_user_turn(body: &str) -> WireTurnMessage {
    WireTurnMessage::plain("user", Some(body.to_owned()))
}

fn inspect_serialized_num_ctx(adapter: &OllamaProvider, model_name: &str) -> usize {
    let payload = adapter.assemble_payload(vec![sample_user_turn("ping")], model_name, 0.5, false, None);
    let doc = serde_json::to_value(payload).expect("test: serialize wire payload");
    doc.pointer("/options/num_ctx")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .expect("test: options.num_ctx integer")
}

#[test]
fn utf8_stream_decoder_handles_split_codepoints_and_rejects_truncation() {
    let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
    let mut output = String::new();
    let euro = "\u{20ac}".as_bytes();
    assert_eq!(euro.len(), 3, "test: 3-byte UTF-8 fixture");

    decoder
        .push(&euro[..2], &mut output)
        .expect("test: split prefix buffered cleanly");
    assert!(output.is_empty(), "test: incomplete codepoint must wait");
    assert_eq!(decoder.pending_len(), 2, "test: two pending bytes retained");

    decoder
        .push(&euro[2..], &mut output)
        .expect("test: trailing byte completes codepoint");
    assert_eq!(output, "\u{20ac}", "test: decoded codepoint matches");
    decoder.finish().expect("test: clean boundary at EOF");

    let mut invalid_decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
    let decode_failure = invalid_decoder
        .push(&[0x80], &mut output)
        .expect_err("test: lone continuation byte fails");
    assert!(
        decode_failure.to_string().contains(STREAM_DECODER_LABEL),
        "test: error carries provider label: {decode_failure}"
    );

    let mut truncated_decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
    let mut scratch = String::new();
    truncated_decoder
        .push(&euro[..1], &mut scratch)
        .expect("test: partial lead byte buffered");
    assert!(
        truncated_decoder.finish().is_err(),
        "test: EOF mid-codepoint reports truncation"
    );
}

#[test]
fn endpoint_url_normalization_and_defaults() {
    let default_adapter = OllamaProvider::new(None, None);
    assert_eq!(default_adapter.endpoint_base, "http://localhost:11434");

    let stripped = OllamaProvider::new(Some("http://192.168.10.20:11434/"), None);
    assert_eq!(stripped.endpoint_base, "http://192.168.10.20:11434");

    let preserved = OllamaProvider::new(Some("http://ollama-box:11434"), None);
    assert_eq!(preserved.endpoint_base, "http://ollama-box:11434");

    let blank = OllamaProvider::new(Some(""), None);
    assert_eq!(blank.endpoint_base, "");
}

#[test]
fn cloud_routing_and_bearer_auth_selection() {
    let remote_authed = OllamaProvider::new(Some("https://ollama.com"), Some("secret-token"));
    let (wire_model, attach_auth) = remote_authed
        .resolve_target("qwen3:cloud")
        .expect("test: remote endpoint with key accepts :cloud");
    assert_eq!(wire_model, "qwen3");
    assert!(attach_auth, "test: remote endpoint attaches bearer auth");

    let (_, plain_remote_auth) = remote_authed
        .resolve_target("qwen3")
        .expect("test: remote plain model succeeds");
    assert!(plain_remote_auth, "test: remote endpoint with key authenticates");

    let local_with_key = OllamaProvider::new(None, Some("secret-token"));
    let local_cloud_err = local_with_key
        .resolve_target("qwen3:cloud")
        .expect_err("test: local endpoint rejects :cloud model");
    assert!(
        local_cloud_err
            .to_string()
            .contains("requested cloud routing, but Ollama endpoint is local"),
        "test: clear local cloud error: {local_cloud_err}"
    );

    let (_, local_plain_auth) = local_with_key
        .resolve_target("llama3")
        .expect("test: local plain model succeeds");
    assert!(!local_plain_auth, "test: loopback never sends bearer token");

    let remote_no_key = OllamaProvider::new(Some("https://ollama.com"), None);
    let missing_key_err = remote_no_key
        .resolve_target("qwen3:cloud")
        .expect_err("test: :cloud requires API key");
    assert!(
        missing_key_err
            .to_string()
            .contains("requested cloud routing, but no API key is configured"),
        "test: clear missing key error: {missing_key_err}"
    );
}

#[test]
fn payload_controls_think_and_stream_flags() {
    let default_adapter = OllamaProvider::new(None, None);
    let unset_doc =
        serde_json::to_value(default_adapter.assemble_payload(vec![sample_user_turn("hi")], "llama3", 0.7, true, None))
            .expect("test: serialize payload");
    assert!(unset_doc.get("think").is_none(), "test: omitted when unconfigured");
    assert_eq!(unset_doc.get("stream"), Some(&serde_json::json!(true)));

    let explicit_adapter = OllamaProvider::new_with_reasoning(None, None, Some(false));
    let explicit_doc = serde_json::to_value(explicit_adapter.assemble_payload(
        vec![sample_user_turn("hi")],
        "llama3",
        0.7,
        false,
        None,
    ))
    .expect("test: serialize payload");
    assert_eq!(explicit_doc.get("think"), Some(&serde_json::json!(false)));
}

#[test]
fn context_window_resolution_precedence_and_clamping() {
    let baseline = OllamaProvider::new(None, None);
    assert_eq!(inspect_serialized_num_ctx(&baseline, "llama3"), 8_192);

    let per_model =
        OllamaProvider::new_with_runtime_options(None, None, None, None, vec![("llama3".to_owned(), 32_768)]);
    assert_eq!(inspect_serialized_num_ctx(&per_model, "llama3"), 32_768);
    assert_eq!(inspect_serialized_num_ctx(&per_model, "ollama/llama3"), 32_768);

    let custom_tag =
        OllamaProvider::new_with_runtime_options(None, None, None, None, vec![("prx_local".to_owned(), 32_768)]);
    assert_eq!(inspect_serialized_num_ctx(&custom_tag, "prx_local"), 32_768);
    assert_eq!(
        inspect_serialized_num_ctx(&custom_tag, "prx_local:latest"),
        8_192,
        "test: non-catalog custom model keeps tag matching exact"
    );

    let sentinel_ignored =
        OllamaProvider::new_with_runtime_options(None, None, None, None, vec![("llama3".to_owned(), 1_000_000)]);
    assert_eq!(inspect_serialized_num_ctx(&sentinel_ignored, "llama3"), 8_192);

    let clamped_router =
        OllamaProvider::new_with_runtime_options(None, None, None, None, vec![("llama3".to_owned(), 128_000)]);
    assert_eq!(inspect_serialized_num_ctx(&clamped_router, "llama3"), 65_536);

    let explicit_override =
        OllamaProvider::new_with_runtime_options(None, None, None, Some(65_536), vec![("llama3".to_owned(), 32_768)]);
    assert_eq!(inspect_serialized_num_ctx(&explicit_override, "llama3"), 65_536);

    let clamped_explicit = OllamaProvider::new_with_runtime_options(None, None, None, Some(128_000), Vec::new());
    assert_eq!(inspect_serialized_num_ctx(&clamped_explicit, "llama3"), 65_536);
}

#[test]
fn eval_counts_produce_reported_usage_only_when_both_are_valid() {
    let valid: SyncChatReply = serde_json::from_str(
        r#"{"message":{"role":"assistant","content":"ok"},"prompt_eval_count":31,"eval_count":9}"#,
    )
    .expect("test: parse valid reply");
    let usage = reported_usage_from_counts(valid.prompt_eval_count.as_ref(), valid.eval_count.as_ref())
        .expect("test: valid integer counts yield usage");
    assert_eq!(usage.source, TokenUsageSource::Reported);
    assert_eq!(usage.prompt_tokens, Some(31));
    assert_eq!(usage.completion_tokens, Some(9));
    assert_eq!(usage.total_tokens, Some(40));

    let malformed: NdjsonStreamFrame =
        serde_json::from_str(r#"{"done":true,"prompt_eval_count":"invalid","eval_count":9}"#)
            .expect("test: parse stream frame");
    assert!(
        reported_usage_from_counts(malformed.prompt_eval_count.as_ref(), malformed.eval_count.as_ref()).is_none(),
        "test: invalid prompt_eval_count must not fabricate reported usage"
    );
}

#[test]
fn structured_reply_separates_thinking_from_visible_output() {
    let with_both: SyncChatReply = serde_json::from_str(
        r#"{"message":{"role":"assistant","content":"Final reply.","thinking":"Internal step 1."}}"#,
    )
    .expect("test: parse reply with thinking");
    let structured = into_structured_chat_response(with_both.message);
    assert_eq!(structured.text.as_deref(), Some("Final reply."));
    assert_eq!(structured.reasoning_content.as_deref(), Some("Internal step 1."));
    assert!(structured.tool_calls.is_empty());

    let thinking_only: SyncChatReply =
        serde_json::from_str(r#"{"message":{"role":"assistant","content":"","thinking":"Private chain of thought"}}"#)
            .expect("test: parse thinking-only reply");
    let fallback = into_structured_chat_response(thinking_only.message);
    let visible = fallback.text.as_deref().unwrap_or_default();
    assert!(
        !visible.contains("Private chain of thought"),
        "test: internal thinking must not leak into visible text: {visible}"
    );
    assert_eq!(fallback.reasoning_content.as_deref(), Some("Private chain of thought"));

    let plain: SyncChatReply =
        serde_json::from_str(r#"{"message":{"role":"assistant"}}"#).expect("test: parse minimal reply");
    let minimal = into_structured_chat_response(plain.message);
    assert_eq!(minimal.text.as_deref(), Some(""));
    assert!(minimal.reasoning_content.is_none());
}

#[test]
fn tool_call_unwrapping_and_loop_serialization() {
    let nested = InboundToolInvocation {
        id: Some("call_nested".to_owned()),
        function: InboundFunctionTarget {
            name: "tool_call".to_owned(),
            arguments: serde_json::json!({
                "name": "shell",
                "arguments": {"command": "date"}
            }),
        },
    };
    let (nested_name, nested_args) = unwrap_invocation_target(&nested);
    assert_eq!(nested_name, "shell");
    assert_eq!(nested_args.get("command"), Some(&serde_json::json!("date")));

    let prefixed = InboundToolInvocation {
        id: Some("call_prefixed".to_owned()),
        function: InboundFunctionTarget {
            name: "tool.shell".to_owned(),
            arguments: serde_json::json!({"command": "pwd"}),
        },
    };
    let (prefixed_name, prefixed_args) = unwrap_invocation_target(&prefixed);
    assert_eq!(prefixed_name, "shell");
    assert_eq!(prefixed_args.get("command"), Some(&serde_json::json!("pwd")));

    let direct = InboundToolInvocation {
        id: Some("call_direct".to_owned()),
        function: InboundFunctionTarget {
            name: "file_read".to_owned(),
            arguments: serde_json::json!({"path": "Cargo.toml"}),
        },
    };
    let (direct_name, direct_args) = unwrap_invocation_target(&direct);
    assert_eq!(direct_name, "file_read");
    assert_eq!(direct_args.get("path"), Some(&serde_json::json!("Cargo.toml")));

    let encoded = serialize_calls_for_text_loop(&[direct]);
    let envelope: serde_json::Value = serde_json::from_str(&encoded).expect("test: loop envelope JSON");
    let arr = envelope["tool_calls"].as_array().expect("test: tool_calls array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["function"]["name"], "file_read");
    assert!(arr[0]["function"]["arguments"].is_string());
}

#[test]
fn history_encoding_unpacks_tool_calls_results_and_images() {
    let turns = vec![
        ChatMessage::assistant(
            r#"{"content":null,"tool_calls":[{"id":"c7","name":"file_read","arguments":"{\"path\":\"README.md\"}"}]}"#,
        ),
        ChatMessage::tool(r#"{"tool_call_id":"c7","content":"contents"}"#),
        ChatMessage::user("Check image [IMAGE:data:image/png;base64,abcd==]"),
    ];

    let wire = encode_history(&turns);
    assert_eq!(wire.len(), 3);

    assert_eq!(wire[0].role, "assistant");
    assert!(wire[0].content.is_none());
    let calls = wire[0].tool_calls.as_ref().expect("test: assistant tool calls");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].call_kind, "function");
    assert_eq!(calls[0].function.name, "file_read");
    assert_eq!(calls[0].function.arguments["path"], "README.md");

    assert_eq!(wire[1].role, "tool");
    assert_eq!(wire[1].tool_name.as_deref(), Some("file_read"));
    assert_eq!(wire[1].content.as_deref(), Some("contents"));

    assert_eq!(wire[2].role, "user");
    assert_eq!(wire[2].content.as_deref(), Some("Check image"));
    assert_eq!(wire[2].images.as_deref(), Some(&["abcd==".to_owned()][..]));
}

#[test]
fn provider_declares_streaming_vision_and_native_tools() {
    let adapter = OllamaProvider::new(None, None);
    let caps = adapter.capabilities();
    assert!(caps.native_tool_calling);
    assert!(caps.vision);
    assert!(adapter.supports_streaming());
    assert!(adapter.supports_native_tools());
}

async fn start_stalling_500_server() -> (
    SocketAddr,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test: bind loopback socket");
    let local_addr = listener.local_addr().expect("test: read local_addr");
    let (release_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();

    let handle = tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let mut req_buf = [0_u8; 8_192];
        let _ = stream.read(&mut req_buf).await;
        let _ = stream
            .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 100000\r\n\r\nmodel exploded")
            .await;
        let _ = stream.flush().await;
        let _ = hold_rx.await;
    });

    (local_addr, release_tx, handle)
}

#[tokio::test]
async fn stalling_error_response_body_obeys_time_bound() {
    let (addr, release_tx, handle) = start_stalling_500_server().await;
    let resp = reqwest::Client::new()
        .post(format!("http://{addr}/api/chat"))
        .send()
        .await
        .expect("test: initial 500 headers arrive");
    assert_eq!(resp.status().as_u16(), 500);

    tokio::time::pause();
    let bounded = tokio::time::timeout(
        super::super::ERROR_BODY_READ_TIMEOUT * 2,
        OllamaProvider::format_http_failure(resp, super::super::ERROR_BODY_READ_TIMEOUT),
    )
    .await;
    tokio::time::resume();

    let _ = release_tx.send(());
    handle.abort();

    let rendered = bounded
        .expect("test: error body reader finishes within timeout")
        .to_string();
    assert!(rendered.contains("500"), "test: status preserved: {rendered}");
    assert!(
        rendered.contains("model exploded"),
        "test: partial body preserved: {rendered}"
    );
}

#[tokio::test]
async fn end_to_end_call_against_stalling_500_terminates_at_error_bound() {
    let (addr, release_tx, handle) = start_stalling_500_server().await;
    let adapter =
        OllamaProvider::new(Some(&format!("http://{addr}")), None).with_error_body_timeout(Duration::from_millis(200));

    let result = tokio::time::timeout(
        Duration::from_secs(10),
        adapter.chat_with_system(None, "ping", "llama3", 0.0),
    )
    .await;

    let _ = release_tx.send(());
    handle.abort();

    let rendered = result
        .expect("test: provider call finishes well before outer timeout")
        .expect_err("test: HTTP 500 surfaces as error")
        .to_string();
    assert!(rendered.contains("500"), "test: status reported: {rendered}");
    assert!(
        rendered.contains("model exploded"),
        "test: partial body reported: {rendered}"
    );
}
