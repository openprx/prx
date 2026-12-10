//! Streaming (SSE) parsing and the Responses API helpers of the OpenAI-compatible provider.

use super::usage::OpenAiCompatibleUsage;
use super::wire::{
    ApiChatResponse, ResponsesInput, ResponsesInputContent, ResponsesInputPart, ResponsesResponse, SseEvent,
    StreamChunkResponse, StreamSseToolCall,
};
use super::{MAX_STREAMED_TOOL_CALL_INDEX, STREAM_DECODER_LABEL};
use crate::providers::liveness;
use crate::providers::traits::{
    ChatMessage, StreamChunk, StreamError, StreamResult, ToolCallChunk, ToolCallChunkStatus,
};
use crate::providers::utf8_stream::SseTextDecoder;
use futures_util::{StreamExt, stream};

/// Buffered state for a single in-flight tool call across SSE chunks.
///
/// OpenAI-compatible providers stream `function.arguments` as incremental JSON
/// fragments keyed by `index`. We accumulate them per-slot and emit a
/// terminal `Completed` [`ToolCallChunk`] once `finish_reason == "tool_calls"`
/// arrives. The same buffer also tracks whether the leading "open" Streaming
/// chunk has already been forwarded so we don't re-emit it on subsequent
/// argument fragments.
#[derive(Debug, Default, Clone)]
pub(super) struct ToolCallBuffer {
    /// Provider-assigned call id, defaulted lazily to a UUID when missing.
    pub(super) id: String,
    /// Function name (must match a registered `ToolSpec.name`).
    pub(super) name: String,
    /// Concatenation of every `function.arguments` fragment observed so far.
    pub(super) arguments: String,
    /// `true` once the leading `Streaming` chunk (open marker) has been
    /// forwarded — prevents duplicate empty-delta chunks when a provider
    /// emits `id` + `name` across multiple frames.
    pub(super) opened: bool,
}

/// Parse SSE (Server-Sent Events) stream from OpenAI-compatible providers.
/// Handles the `data: {...}` format and `[DONE]` sentinel.
///
/// Returns `None` on blank/comment lines (no-op). Returns `Some(SseEvent)`
/// for every `data:` payload, including the `[DONE]` sentinel and chunks
/// whose only meaningful field is `finish_reason` — the caller needs those
/// to flush the tool-call buffer.
pub(super) fn parse_sse_line(line: &str) -> StreamResult<Option<SseEvent>> {
    let line = line.trim();

    // Skip empty lines and comments
    if line.is_empty() || line.starts_with(':') {
        return Ok(None);
    }

    // SSE format: "data: {...}"
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(None);
    };
    let data = data.trim();

    // Check for [DONE] sentinel
    if data == "[DONE]" {
        return Ok(Some(SseEvent {
            done_sentinel: true,
            ..SseEvent::default()
        }));
    }

    // Parse JSON delta
    let chunk: StreamChunkResponse = serde_json::from_str(data).map_err(StreamError::Json)?;
    if let Some(error) = chunk.error {
        // An in-stream error ends the turn. Parsed as an empty chunk, it used
        // to be skipped, and the end-of-stream flush then ran a half call.
        return Err(crate::providers::reliable::in_stream_error_object(
            "OpenAI-compatible",
            error.kind,
            error.code,
            error.message,
        ));
    }

    let response_id = chunk
        .id
        .as_deref()
        .and_then(crate::llm::route_decision::sanitize_provider_response_id);
    let usage = chunk.usage.and_then(OpenAiCompatibleUsage::into_reported);
    let Some(choice) = chunk.choices.into_iter().next() else {
        return Ok((usage.is_some() || response_id.is_some()).then_some(SseEvent {
            usage,
            response_id,
            ..SseEvent::default()
        }));
    };

    let content = choice.delta.content.filter(|c| !c.is_empty());
    let reasoning = choice.delta.reasoning_content.filter(|r| !r.is_empty());
    let tool_call_deltas = choice.delta.tool_calls.unwrap_or_default();
    let finish_reason = choice.finish_reason;

    let event = SseEvent {
        content,
        reasoning,
        tool_call_deltas,
        finish_reason,
        usage,
        response_id,
        done_sentinel: false,
    };

    if event.is_noop() {
        return Ok(None);
    }

    Ok(Some(event))
}

/// Apply a vec of tool_call deltas onto the index-keyed buffer.
///
/// **S3 T3-2-D**: in addition to accumulating fragments into the buffer, this
/// returns a vec of `Streaming`-status [`ToolCallChunk`]s in observation order
/// so the caller can emit them incrementally. The streaming protocol mirrors
/// the OpenAI provider's behaviour (`T3-2-B`):
///
/// - The first delta for a given index carrying `id`/`name` emits a leading
///   `Streaming` chunk with `arguments_delta = Some("")` so the driver sees
///   the call has been opened, even before any argument fragment arrives.
/// - Each subsequent delta carrying a `function.arguments` fragment emits a
///   `Streaming` chunk with `arguments_delta = Some(fragment)`.
///
/// `id` is sourced from whichever delta first carried it; when no provider id
/// ever arrives, a UUID is minted lazily on the flush path and recorded back
/// into the buffer so the matching `Completed` chunk shares the same id.
///
/// The buffer is indexed by the server-supplied `index`, so an index above
/// [`MAX_STREAMED_TOOL_CALL_INDEX`] is refused as malformed SSE instead of
/// growing the buffer to whatever the upstream names.
pub(super) fn apply_tool_call_deltas(
    buf: &mut Vec<ToolCallBuffer>,
    deltas: Vec<StreamSseToolCall>,
) -> StreamResult<Vec<ToolCallChunk>> {
    let mut streaming = Vec::with_capacity(deltas.len());

    for delta in deltas {
        let slot = delta.index;
        if slot > MAX_STREAMED_TOOL_CALL_INDEX {
            return Err(crate::providers::reliable::tool_call_index_over_limit(
                "OpenAI-compatible",
                slot,
                MAX_STREAMED_TOOL_CALL_INDEX,
            ));
        }
        while buf.len() <= slot {
            buf.push(ToolCallBuffer::default());
        }
        let Some(entry) = buf.get_mut(slot) else {
            continue;
        };

        let mut saw_open_signal = false;
        if let Some(id) = delta.id {
            if !id.is_empty() {
                entry.id = id;
                saw_open_signal = true;
            }
        }
        let mut arg_fragment: Option<String> = None;
        if let Some(func) = delta.function {
            if let Some(name) = func.name {
                if !name.is_empty() {
                    entry.name = name;
                    saw_open_signal = true;
                }
            }
            if let Some(args) = func.arguments {
                if !args.is_empty() {
                    entry.arguments.push_str(&args);
                    arg_fragment = Some(args);
                }
            }
        }

        // Defensive: skip deltas that carried neither identifying info nor an
        // argument fragment (should not happen on well-formed OpenAI streams).
        if !saw_open_signal && arg_fragment.is_none() {
            continue;
        }

        // Hold the streaming chunk until at least the function name is known —
        // consumers key on `name` to route the call.
        if entry.name.is_empty() {
            continue;
        }

        if entry.id.is_empty() {
            entry.id = uuid::Uuid::new_v4().to_string();
        }

        // Emit a leading "open" chunk exactly once per index, then one chunk
        // per non-empty argument fragment.
        if !entry.opened {
            entry.opened = true;
            streaming.push(ToolCallChunk {
                id: entry.id.clone(),
                name: entry.name.clone(),
                args: String::new(),
                index: slot,
                arguments_delta: Some(String::new()),
                status: ToolCallChunkStatus::Streaming,
            });
        }

        if let Some(fragment) = arg_fragment {
            streaming.push(ToolCallChunk {
                id: entry.id.clone(),
                name: entry.name.clone(),
                args: String::new(),
                index: slot,
                arguments_delta: Some(fragment),
                status: ToolCallChunkStatus::Streaming,
            });
        }
    }

    Ok(streaming)
}

/// Flush the tool_call buffer into terminal `Completed` chunks.
///
/// **S3 T3-2-D**: invoked when `finish_reason == "tool_calls"` arrives. The
/// driver-side aggregator treats `Completed.args` as authoritative, so this
/// must always return the full concatenated argument JSON (falling back to
/// `"{}"` when no fragments were observed).
pub(super) fn flush_tool_call_buffer(buf: &[ToolCallBuffer]) -> Vec<ToolCallChunk> {
    buf.iter()
        .enumerate()
        .filter(|(_, entry)| !entry.name.is_empty())
        .map(|(idx, entry)| {
            let id = if entry.id.is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                entry.id.clone()
            };
            let args = if entry.arguments.is_empty() {
                "{}".to_string()
            } else {
                entry.arguments.clone()
            };
            ToolCallChunk {
                id,
                name: entry.name.clone(),
                args,
                index: idx,
                arguments_delta: None,
                status: ToolCallChunkStatus::Completed,
            }
        })
        .collect()
}

/// Convert SSE byte stream to text chunks.
///
/// **S3 T3-2-D**: in addition to forwarding visible-content and reasoning
/// deltas, this maintains an index-keyed [`ToolCallBuffer`] across SSE frames
/// so each `delta.tool_calls[]` fragment is surfaced as an incremental
/// `Streaming` [`ToolCallChunk`]. When `finish_reason == "tool_calls"` is
/// observed, the buffer is flushed into a single terminal `tool_call_chunk`
/// carrying one `Completed` entry per accumulated index.
pub(crate) fn sse_bytes_to_chunks(
    response: reqwest::Response,
    count_tokens: bool,
) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
    // Create a channel to send chunks
    let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(100);

    crate::providers::compatible::spawn_until_closed(tx.clone(), async move {
        // Buffer for incomplete lines
        let mut buffer = String::new();
        // Byte-level decoder: HTTP chunk boundaries do not respect UTF-8
        // character boundaries, so a split character is carried over instead of
        // aborting the stream. `buffer` above stays the SSE *line* accumulator.
        let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
        let mut saw_sse_event = false;
        let mut saw_non_sse_line = false;
        let mut saw_usage = false;
        let mut completion_chars: usize = 0;
        // Per-index tool-call accumulator. Carried across all SSE frames so
        // argument fragments split across multiple `data:` lines aggregate
        // correctly before flush.
        let mut tool_buf: Vec<ToolCallBuffer> = Vec::new();
        let mut saw_done = false;

        // Get response body as bytes stream
        match response.error_for_status_ref() {
            Ok(_) => {}
            Err(e) => {
                let _ = tx.send(Err(StreamError::from(e))).await;
                return;
            }
        }

        let header_response_id = crate::providers::traits::response_id_from_headers(response.headers());
        let mut stream_response_id: Option<String> = None;
        let mut bytes_stream = liveness::watch(response, STREAM_DECODER_LABEL, liveness::Framing::Sse);

        loop {
            // Stop reading as soon as nobody consumes the stream (the turn
            // ended or was cancelled). The streaming client has
            // no whole-request deadline, so otherwise this task and its
            // connection would wait on a silent server indefinitely.
            let next = tokio::select! {
                () = tx.closed() => return,
                next = bytes_stream.next() => next,
            };
            let Some(item) = next else {
                break;
            };
            match item {
                Ok(bytes) => {
                    // Decode bytes into the line buffer, carrying any character
                    // that straddles this chunk and the next.
                    if let Err(e) = decoder.push(&bytes, &mut buffer) {
                        let _ = tx.send(Err(e)).await;
                        break;
                    }

                    // Process complete lines. `drain(..=pos)` already removes the
                    // terminator from `buffer`; the previous re-slice into
                    // `buffer[pos+1..]` was a dangling index relative to the
                    // already-shortened vector and would panic (e.g. `buffer == "\n"`
                    // → `drain` yields `""` and the empty buffer has no `[1..]`).
                    while let Some(pos) = buffer.find('\n') {
                        let line = buffer.drain(..=pos).collect::<String>();
                        let trimmed = line.trim();
                        if !trimmed.is_empty() && !trimmed.starts_with(':') && !trimmed.starts_with("data:") {
                            saw_non_sse_line = true;
                        }

                        match parse_sse_line(&line) {
                            Ok(Some(event)) => {
                                saw_sse_event = true;
                                if stream_response_id.is_none() && event.response_id.is_some() {
                                    stream_response_id = event.response_id;
                                }
                                // `[DONE]` carries no payload; nothing else to emit.
                                if event.done_sentinel {
                                    saw_done = true;
                                    continue;
                                }
                                if let Some(usage) = event.usage {
                                    saw_usage = true;
                                    if tx.send(Ok(StreamChunk::usage(usage))).await.is_err() {
                                        return;
                                    }
                                }
                                // Emit a separate StreamChunk for visible content
                                // and reasoning so consumers can route them
                                // independently. They are never merged.
                                if let Some(content) = event.content {
                                    completion_chars = completion_chars.saturating_add(content.chars().count());
                                    let mut chunk = StreamChunk::delta(content);
                                    if count_tokens {
                                        chunk = chunk.with_token_estimate();
                                    }
                                    if tx.send(Ok(chunk)).await.is_err() {
                                        return; // Receiver dropped
                                    }
                                }
                                if let Some(reasoning) = event.reasoning {
                                    completion_chars = completion_chars.saturating_add(reasoning.chars().count());
                                    let mut chunk = StreamChunk::reasoning_delta(reasoning);
                                    if count_tokens {
                                        chunk = chunk.with_token_estimate();
                                    }
                                    if tx.send(Ok(chunk)).await.is_err() {
                                        return; // Receiver dropped
                                    }
                                }
                                if !event.tool_call_deltas.is_empty() {
                                    let streaming = match apply_tool_call_deltas(&mut tool_buf, event.tool_call_deltas)
                                    {
                                        Ok(streaming) => streaming,
                                        Err(e) => {
                                            let _ = tx.send(Err(e)).await;
                                            return;
                                        }
                                    };
                                    if !streaming.is_empty()
                                        && tx.send(Ok(StreamChunk::tool_call_chunk(streaming))).await.is_err()
                                    {
                                        return; // Receiver dropped
                                    }
                                }
                                if let Some(finish) = event.finish_reason {
                                    // Cut by the output cap or a filter while a
                                    // call is buffered: the call is unfinished,
                                    // even if `[DONE]` follows. Never flush it.
                                    if finish == "content_filter" && !tool_buf.is_empty() {
                                        let _ = tx
                                            .send(Err(crate::providers::reliable::content_filter_stop(
                                                "OpenAI-compatible",
                                                "finish_reason content_filter inside a tool call; it was not run",
                                            )))
                                            .await;
                                        return;
                                    }
                                    if finish == "length" && !tool_buf.is_empty() {
                                        let _ = tx
                                            .send(Err(StreamError::Provider(
                                                "OpenAI-compatible stream ended (finish_reason length) inside a tool \
                                                 call; it was not run"
                                                    .to_string(),
                                            )))
                                            .await;
                                        return;
                                    }
                                    // Any other finish with a call that got its
                                    // name but not one argument byte: downstream
                                    // it cannot be told apart from a no-argument
                                    // call and would run as `{}`. Mirrors the
                                    // direct OpenAI rule.
                                    if finish != "tool_calls"
                                        && tool_buf
                                            .iter()
                                            .any(|entry| !entry.name.is_empty() && entry.arguments.trim().is_empty())
                                    {
                                        let _ = tx
                                            .send(Err(StreamError::Provider(format!(
                                                "OpenAI-compatible stream ended (finish_reason {finish}) with an \
                                                 incomplete tool call; it was not run"
                                            ))))
                                            .await;
                                        return;
                                    }
                                    if finish == "tool_calls" && !tool_buf.is_empty() {
                                        let calls = flush_tool_call_buffer(&tool_buf);
                                        tool_buf.clear();
                                        if !calls.is_empty()
                                            && tx.send(Ok(StreamChunk::tool_call_chunk(calls))).await.is_err()
                                        {
                                            return; // Receiver dropped
                                        }
                                    }
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                let _ = tx.send(Err(e)).await;
                                return;
                            }
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    break;
                }
            }
        }

        // A character left half-decoded when the body ended is real truncation.
        if let Err(e) = decoder.finish() {
            let _ = tx.send(Err(e)).await;
            return;
        }

        let trailing = buffer.trim();
        if !trailing.is_empty() {
            let preview = trailing.chars().take(200).collect::<String>();
            let _ = tx
                .send(Err(StreamError::InvalidSse(format!(
                    "OpenAI-compatible SSE stream ended with incomplete trailing data: {preview}"
                ))))
                .await;
            return;
        }

        if !saw_sse_event && saw_non_sse_line {
            let _ = tx
                .send(Err(StreamError::InvalidSse(
                    "OpenAI-compatible streaming response did not contain any SSE data events".to_string(),
                )))
                .await;
            return;
        }

        // A body that ended without `[DONE]` while calls were still buffered
        // was cut, possibly in the middle of their arguments: fail instead of
        // flushing half a call.
        if !saw_done && !tool_buf.is_empty() {
            let _ = tx
                .send(Err(StreamError::InvalidSse(
                    "OpenAI-compatible stream ended before [DONE] with a tool call still open".to_string(),
                )))
                .await;
            return;
        }

        // Calls still buffered here never got a `finish_reason`. A call that
        // got its name but not one argument byte cannot be told apart from a
        // no-argument call downstream and would run as `{}`: fail the stream
        // (parity with the direct OpenAI `[DONE]` rule).
        if tool_buf
            .iter()
            .any(|entry| !entry.name.is_empty() && entry.arguments.trim().is_empty())
        {
            let _ = tx
                .send(Err(StreamError::Provider(
                    "OpenAI-compatible stream ended ([DONE] without finish_reason) with an incomplete tool call; \
                     it was not run"
                        .to_string(),
                )))
                .await;
            return;
        }

        // Defensive flush: if the stream ended without an explicit
        // `finish_reason == "tool_calls"` marker (some providers omit it for
        // single-call turns), surface the buffered tool calls anyway so the
        // driver does not lose them.
        if !tool_buf.is_empty() {
            let calls = flush_tool_call_buffer(&tool_buf);
            if !calls.is_empty() {
                let _ = tx.send(Ok(StreamChunk::tool_call_chunk(calls))).await;
            }
        }

        if !saw_usage && completion_chars > 0 {
            let accumulator = crate::llm::route_decision::ProviderUsageAccumulator::new();
            let usage = accumulator.finish_or_estimate_completion_chars(completion_chars);
            if tx.send(Ok(StreamChunk::usage(usage))).await.is_err() {
                return;
            }
        }

        // Send final chunk
        let _ = tx
            .send(Ok(
                StreamChunk::final_chunk().with_provider_response_id(stream_response_id.or(header_response_id))
            ))
            .await;
    });

    // Convert channel receiver to stream
    stream::unfold(rx, |mut rx| async { rx.recv().await.map(|chunk| (chunk, rx)) }).boxed()
}

/// Spawn a provider streaming task that is dropped as soon as nobody reads
/// its output.
///
/// The task waits in places that are not chunk reads: the HTTP send until the
/// server answers with headers, reading an error body, rate-limit and backoff
/// waits. A streaming client has no whole-request deadline, so a server that
/// accepts a request and never answers held the task and its connection
/// forever once the turn was abandoned. Racing the whole task against
/// `tx.closed()` drops it, and with it the in-flight request and connection,
/// the moment the last receiver is gone. While the consumer still holds the
/// stream `closed()` cannot fire, so no output is lost.
pub(crate) fn spawn_until_closed<F>(tx: tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>, task: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    crate::providers::parameter_capture::spawn(async move {
        tokio::select! {
            () = tx.closed() => {}
            () = task => {}
        }
    });
}

/// Forward `chunks` into `tx` until the stream ends or nobody reads `tx`.
///
/// A forwarding task that only notices a dropped receiver on its next send
/// keeps the inner stream, and with it the provider's connection, alive for
/// as long as a silent server stays silent. Racing the next chunk against
/// `tx.closed()` drops the inner stream as soon as the consumer is gone.
pub(crate) async fn forward_stream_until_closed(
    mut chunks: stream::BoxStream<'static, StreamResult<StreamChunk>>,
    tx: &tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
) {
    loop {
        let next = tokio::select! {
            () = tx.closed() => return,
            next = chunks.next() => next,
        };
        let Some(chunk) = next else {
            return;
        };
        if tx.send(chunk).await.is_err() {
            return;
        }
    }
}

pub(super) fn first_nonempty(text: Option<&str>) -> Option<String> {
    text.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

pub(super) fn normalize_responses_role(role: &str) -> &'static str {
    match role {
        "assistant" => "assistant",
        "tool" => "assistant",
        _ => "user",
    }
}

pub(super) fn build_responses_prompt(messages: &[ChatMessage]) -> (Option<String>, Vec<ResponsesInput>) {
    let mut instructions_parts = Vec::new();
    let mut input = Vec::new();

    for message in messages {
        if message.content.trim().is_empty() {
            continue;
        }

        if message.role == "system" {
            instructions_parts.push(message.content.clone());
            continue;
        }

        let content = if message.role == "user" {
            build_responses_user_content(&message.content)
        } else {
            ResponsesInputContent::Text(message.content.clone())
        };

        input.push(ResponsesInput {
            role: normalize_responses_role(&message.role).to_string(),
            content,
        });
    }

    let instructions = if instructions_parts.is_empty() {
        None
    } else {
        Some(instructions_parts.join("\n\n"))
    };

    (instructions, input)
}

fn build_responses_user_content(content: &str) -> ResponsesInputContent {
    let (cleaned_text, image_refs) = crate::multimodal::parse_image_markers(content);
    if image_refs.is_empty() {
        return ResponsesInputContent::Text(content.to_string());
    }

    let mut parts = Vec::with_capacity(image_refs.len().saturating_add(1));
    let trimmed = cleaned_text.trim();
    if !trimmed.is_empty() {
        parts.push(ResponsesInputPart::InputText {
            text: trimmed.to_string(),
        });
    }
    for image_url in image_refs {
        parts.push(ResponsesInputPart::InputImage { image_url });
    }

    if parts.is_empty() {
        ResponsesInputContent::Text(content.to_string())
    } else {
        ResponsesInputContent::Parts(parts)
    }
}

pub(super) fn extract_responses_text(response: ResponsesResponse) -> Option<String> {
    if let Some(text) = first_nonempty(response.output_text.as_deref()) {
        return Some(text);
    }

    for item in &response.output {
        for content in &item.content {
            if content.kind.as_deref() == Some("output_text") {
                if let Some(text) = first_nonempty(content.text.as_deref()) {
                    return Some(text);
                }
            }
        }
    }

    for item in &response.output {
        for content in &item.content {
            if let Some(text) = first_nonempty(content.text.as_deref()) {
                return Some(text);
            }
        }
    }

    None
}

pub(super) fn compact_sanitized_body_snippet(body: &str) -> String {
    crate::providers::sanitize_api_error(body)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn parse_chat_response_body(provider_name: &str, body: &str) -> anyhow::Result<ApiChatResponse> {
    serde_json::from_str::<ApiChatResponse>(body).map_err(|error| {
        let snippet = compact_sanitized_body_snippet(body);
        anyhow::anyhow!("{provider_name} API returned an unexpected chat-completions payload: {error}; body={snippet}")
    })
}

pub(super) fn parse_responses_response_body(provider_name: &str, body: &str) -> anyhow::Result<ResponsesResponse> {
    serde_json::from_str::<ResponsesResponse>(body).map_err(|error| {
        let snippet = compact_sanitized_body_snippet(body);
        anyhow::anyhow!("{provider_name} Responses API returned an unexpected payload: {error}; body={snippet}")
    })
}
