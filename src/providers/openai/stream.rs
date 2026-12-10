//! OpenAI Chat Completions SSE parser, bounded index-keyed tool accumulator, and stream pump.

use super::wire::OpenAiUsage;
use crate::llm::route_decision::{ProviderUsageAccumulator, TokenUsage, sanitize_provider_response_id};
use crate::providers::traits::{
    StreamChunk, StreamError, StreamResult, ToolCallChunk, ToolCallChunkStatus, response_id_from_headers,
};
use crate::providers::utf8_stream::SseTextDecoder;
use futures_util::StreamExt;
use serde::Deserialize;

pub(super) const STREAM_DECODER_LABEL: &str = "OpenAI";
pub(super) const MAX_STREAMED_TOOL_CALL_INDEX: usize = 128;

#[derive(Debug, Deserialize)]
struct SseEnvelope {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    choices: Vec<SseChoice>,
    #[serde(default)]
    usage: Option<OpenAiUsage>,
    #[serde(default)]
    error: Option<SseErrorDetail>,
}

#[derive(Debug, Default, Deserialize)]
struct SseErrorDetail {
    #[serde(default)]
    message: Option<String>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    code: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct SseChoice {
    delta: SseDeltaPayload,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct SseDeltaPayload {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<StreamSseToolCall>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct StreamSseToolCall {
    #[serde(default)]
    pub(super) index: usize,
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) function: Option<StreamSseFunction>,
}

#[derive(Debug, Deserialize)]
pub(super) struct StreamSseFunction {
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) arguments: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub(super) struct ToolCallBuffer {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) arguments: String,
}

#[derive(Debug, Default)]
pub(super) struct OpenAiSseEvent {
    pub(super) content: Option<String>,
    pub(super) reasoning: Option<String>,
    pub(super) tool_call_deltas: Vec<StreamSseToolCall>,
    pub(super) finish_reason: Option<String>,
    pub(super) usage: Option<TokenUsage>,
    pub(super) response_id: Option<String>,
    pub(super) done_sentinel: bool,
}

/// Decode one newline-terminated SSE line into a structured [`OpenAiSseEvent`].
pub(super) fn parse_openai_sse_line(raw_line: &str) -> StreamResult<Option<OpenAiSseEvent>> {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() || trimmed.starts_with(':') {
        return Ok(None);
    }
    let Some(after_prefix) = trimmed.strip_prefix("data:") else {
        return Ok(None);
    };
    let json_text = after_prefix.trim();
    if json_text == "[DONE]" {
        return Ok(Some(OpenAiSseEvent {
            done_sentinel: true,
            ..OpenAiSseEvent::default()
        }));
    }

    let envelope: SseEnvelope = serde_json::from_str(json_text).map_err(StreamError::Json)?;
    if let Some(in_stream_err) = envelope.error {
        return Err(crate::providers::reliable::in_stream_error_object(
            "OpenAI",
            in_stream_err.kind,
            in_stream_err.code,
            in_stream_err.message,
        ));
    }

    let response_id = envelope.id.as_deref().and_then(sanitize_provider_response_id);
    let usage = envelope.usage.and_then(OpenAiUsage::into_reported);

    let Some(first_choice) = envelope.choices.into_iter().next() else {
        if usage.is_some() || response_id.is_some() {
            return Ok(Some(OpenAiSseEvent {
                usage,
                response_id,
                ..OpenAiSseEvent::default()
            }));
        }
        return Ok(None);
    };

    Ok(Some(OpenAiSseEvent {
        content: first_choice.delta.content.filter(|s| !s.is_empty()),
        reasoning: first_choice.delta.reasoning_content.filter(|s| !s.is_empty()),
        tool_call_deltas: first_choice.delta.tool_calls.unwrap_or_default(),
        finish_reason: first_choice.finish_reason,
        usage,
        response_id,
        done_sentinel: false,
    }))
}

/// Accumulate incremental `tool_calls` fragments by `index` (bounded to [`MAX_STREAMED_TOOL_CALL_INDEX`])
/// and emit `Streaming` [`ToolCallChunk`] notifications.
pub(super) fn apply_tool_call_deltas(
    slots: &mut Vec<ToolCallBuffer>,
    deltas: Vec<StreamSseToolCall>,
) -> StreamResult<Vec<ToolCallChunk>> {
    let mut emitted = Vec::with_capacity(deltas.len());

    for delta in deltas {
        let idx = delta.index;
        if idx > MAX_STREAMED_TOOL_CALL_INDEX {
            return Err(crate::providers::reliable::tool_call_index_over_limit(
                "OpenAI",
                idx,
                MAX_STREAMED_TOOL_CALL_INDEX,
            ));
        }
        if slots.len() <= idx {
            slots.resize_with(idx + 1, ToolCallBuffer::default);
        }
        let Some(slot_buf) = slots.get_mut(idx) else {
            continue;
        };

        let mut saw_metadata = if let Some(call_id) = delta.id
            && !call_id.is_empty()
        {
            slot_buf.id = call_id;
            true
        } else {
            false
        };

        let mut arg_piece: Option<String> = None;
        if let Some(fn_part) = delta.function {
            if let Some(fn_name) = fn_part.name
                && !fn_name.is_empty()
            {
                slot_buf.name = fn_name;
                saw_metadata = true;
            }
            if let Some(fragment) = fn_part.arguments {
                slot_buf.arguments.push_str(&fragment);
                arg_piece = Some(fragment);
            }
        }

        if (!saw_metadata && arg_piece.is_none()) || slot_buf.name.is_empty() {
            continue;
        }
        if slot_buf.id.is_empty() {
            slot_buf.id = uuid::Uuid::new_v4().to_string();
        }

        emitted.push(ToolCallChunk {
            id: slot_buf.id.clone(),
            name: slot_buf.name.clone(),
            args: String::new(),
            index: idx,
            arguments_delta: Some(arg_piece.unwrap_or_default()),
            status: ToolCallChunkStatus::Streaming,
        });
    }

    Ok(emitted)
}

/// Convert all named slots in `slots` into terminal `Completed` [`ToolCallChunk`] items.
pub(super) fn flush_tool_call_buffer(slots: &[ToolCallBuffer]) -> Vec<ToolCallChunk> {
    slots
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.name.is_empty())
        .map(|(idx, entry)| {
            let call_id = if entry.id.is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                entry.id.clone()
            };
            let full_args = if entry.arguments.is_empty() {
                "{}".to_string()
            } else {
                entry.arguments.clone()
            };
            ToolCallChunk {
                id: call_id,
                name: entry.name.clone(),
                args: full_args,
                index: idx,
                arguments_delta: None,
                status: ToolCallChunkStatus::Completed,
            }
        })
        .collect()
}

fn has_argumentless_named_call(slots: &[ToolCallBuffer]) -> bool {
    slots
        .iter()
        .any(|entry| !entry.name.is_empty() && entry.arguments.trim().is_empty())
}

pub(super) async fn pump_openai_sse_response(
    http_resp: reqwest::Response,
    estimate_tokens: bool,
    tx: tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
) {
    let header_id = response_id_from_headers(http_resp.headers());
    let mut wire_id: Option<String> = None;
    let mut tool_slots: Vec<ToolCallBuffer> = Vec::new();
    let mut reported_usage_emitted = false;
    let mut watched_stream = crate::providers::liveness::watch(
        http_resp,
        STREAM_DECODER_LABEL,
        crate::providers::liveness::Framing::Sse,
    );
    let mut line_buf = String::new();
    let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
    let mut streamed_chars: usize = 0;
    let mut final_emitted = false;
    let mut observed_sse_data = false;
    let mut observed_other_line = false;
    let mut observed_finish_reason = false;

    'stream_loop: loop {
        let next_chunk = tokio::select! {
            () = tx.closed() => return,
            item = watched_stream.next() => item,
        };
        let Some(chunk_res) = next_chunk else {
            break 'stream_loop;
        };
        let raw_bytes = match chunk_res {
            Ok(bytes) => bytes,
            Err(err) => {
                let _ = tx.send(Err(err)).await;
                return;
            }
        };
        if let Err(err) = decoder.push(&raw_bytes, &mut line_buf) {
            let _ = tx.send(Err(err)).await;
            return;
        }

        while let Some(nl_idx) = line_buf.find('\n') {
            let raw_line: String = line_buf.drain(..=nl_idx).collect();
            let trimmed = raw_line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with(':') && !trimmed.starts_with("data:") {
                observed_other_line = true;
            }

            let ev = match parse_openai_sse_line(&raw_line) {
                Ok(Some(parsed)) => parsed,
                Ok(None) => continue,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };
            observed_sse_data = true;
            if wire_id.is_none() && ev.response_id.is_some() {
                wire_id = ev.response_id;
            }

            if ev.done_sentinel {
                if !tool_slots.is_empty() {
                    if has_argumentless_named_call(&tool_slots) {
                        let _ = tx
                            .send(Err(StreamError::Provider(
                                "OpenAI ended the message ([DONE] without finish_reason) with an incomplete \
                                 tool call; it was not run"
                                    .to_string(),
                            )))
                            .await;
                        return;
                    }
                    let completed = flush_tool_call_buffer(&tool_slots);
                    tool_slots.clear();
                    if !completed.is_empty() && tx.send(Ok(StreamChunk::tool_call_chunk(completed))).await.is_err() {
                        return;
                    }
                }
                if !reported_usage_emitted && streamed_chars > 0 {
                    let estimated = ProviderUsageAccumulator::new().finish_or_estimate_completion_chars(streamed_chars);
                    let _ = tx.send(Ok(StreamChunk::usage(estimated))).await;
                }
                let _ = tx
                    .send(Ok(StreamChunk::final_chunk()
                        .with_provider_response_id(wire_id.take().or_else(|| header_id.clone()))))
                    .await;
                final_emitted = true;
                break 'stream_loop;
            }

            if let Some(usage) = ev.usage {
                reported_usage_emitted = true;
                if tx.send(Ok(StreamChunk::usage(usage))).await.is_err() {
                    return;
                }
            }

            if !ev.tool_call_deltas.is_empty() {
                let deltas = match apply_tool_call_deltas(&mut tool_slots, ev.tool_call_deltas) {
                    Ok(chunks) => chunks,
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                };
                if !deltas.is_empty() && tx.send(Ok(StreamChunk::tool_call_chunk(deltas))).await.is_err() {
                    return;
                }
            }

            if let Some(prose) = ev.content {
                streamed_chars = streamed_chars.saturating_add(prose.chars().count());
                let mut chunk = StreamChunk::delta(prose);
                if estimate_tokens {
                    chunk = chunk.with_token_estimate();
                }
                if tx.send(Ok(chunk)).await.is_err() {
                    return;
                }
            }

            if let Some(thought) = ev.reasoning {
                streamed_chars = streamed_chars.saturating_add(thought.chars().count());
                let mut chunk = StreamChunk::reasoning_delta(thought);
                if estimate_tokens {
                    chunk = chunk.with_token_estimate();
                }
                if tx.send(Ok(chunk)).await.is_err() {
                    return;
                }
            }

            if let Some(stop_kind) = ev.finish_reason.as_deref() {
                observed_finish_reason = true;
                if stop_kind == "content_filter" {
                    let _ = tx
                        .send(Err(crate::providers::reliable::content_filter_stop(
                            "OpenAI",
                            "finish_reason content_filter",
                        )))
                        .await;
                    return;
                }
                if stop_kind == "length" && !tool_slots.is_empty() {
                    let _ = tx
                        .send(Err(StreamError::Provider(
                            "OpenAI stopped at the output length limit inside a tool call; its arguments \
                             are truncated and the call was not run"
                                .to_string(),
                        )))
                        .await;
                    return;
                }
                if stop_kind != "tool_calls" && !tool_slots.is_empty() && has_argumentless_named_call(&tool_slots) {
                    let _ = tx
                        .send(Err(StreamError::Provider(format!(
                            "OpenAI ended the message (finish_reason {stop_kind}) with an incomplete tool \
                             call; it was not run"
                        ))))
                        .await;
                    return;
                }
                if !tool_slots.is_empty() {
                    let completed = flush_tool_call_buffer(&tool_slots);
                    tool_slots.clear();
                    if !completed.is_empty() && tx.send(Ok(StreamChunk::tool_call_chunk(completed))).await.is_err() {
                        return;
                    }
                }
            }
        }
    }

    if !final_emitted {
        if let Err(err) = decoder.finish() {
            let _ = tx.send(Err(err)).await;
            return;
        }

        let leftover = line_buf.trim();
        if !leftover.is_empty() {
            let snippet: String = leftover.chars().take(200).collect();
            let _ = tx
                .send(Err(StreamError::InvalidSse(format!(
                    "OpenAI SSE stream ended with incomplete trailing data: {snippet}"
                ))))
                .await;
            return;
        }

        if !observed_sse_data && observed_other_line {
            let _ = tx
                .send(Err(StreamError::InvalidSse(
                    "OpenAI streaming response did not contain any SSE data events".to_string(),
                )))
                .await;
            return;
        }

        if observed_finish_reason && tool_slots.is_empty() {
            if !reported_usage_emitted && streamed_chars > 0 {
                let estimated = ProviderUsageAccumulator::new().finish_or_estimate_completion_chars(streamed_chars);
                let _ = tx.send(Ok(StreamChunk::usage(estimated))).await;
            }
            let _ = tx
                .send(Ok(
                    StreamChunk::final_chunk().with_provider_response_id(wire_id.take().or(header_id))
                ))
                .await;
            return;
        }

        let _ = tx
            .send(Err(StreamError::InvalidSse(
                "OpenAI stream ended before [DONE]; the response is incomplete".to_string(),
            )))
            .await;
    }
}
