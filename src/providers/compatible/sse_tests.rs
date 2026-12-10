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
use super::tests::make_provider;
use super::*;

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
