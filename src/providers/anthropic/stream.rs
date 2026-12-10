//! Anthropic Messages API SSE event decoder, incremental tool-use state machine, and stream pump.

use super::wire::AnthropicUsage;
use crate::llm::route_decision::{ProviderUsageAccumulator, sanitize_provider_response_id};
use crate::providers::traits::{
    StreamChunk, StreamError, StreamResult, ToolCallChunk, ToolCallChunkStatus, response_id_from_headers,
};
use crate::providers::utf8_stream::SseTextDecoder;
use futures_util::StreamExt;
use serde::Deserialize;
use std::collections::HashMap;

pub(super) const STREAM_DECODER_LABEL: &str = "Anthropic";

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(super) struct AnthropicSseContentBlock {
    #[serde(rename = "type")]
    pub(super) kind: String,
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) text: Option<String>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub(super) struct AnthropicSseDelta {
    #[serde(rename = "type")]
    pub(super) kind: String,
    #[serde(default)]
    pub(super) text: Option<String>,
    #[serde(default)]
    pub(super) thinking: Option<String>,
    #[serde(default)]
    pub(super) partial_json: Option<String>,
}

#[derive(Debug, Default)]
pub(super) struct AnthropicBlockState {
    kind: String,
    tool_id: String,
    tool_name: String,
    tool_args: String,
    tool_order: usize,
}

#[derive(Debug, Default)]
pub(super) struct AnthropicStreamState {
    pub(super) blocks: HashMap<usize, AnthropicBlockState>,
    next_ordinal: usize,
    pub(super) last_block_is_tool_use: bool,
}

impl AnthropicStreamState {
    const fn allocate_tool_ordinal(&mut self) -> usize {
        let allocated = self.next_ordinal;
        self.next_ordinal = self.next_ordinal.saturating_add(1);
        allocated
    }

    pub(super) fn on_content_block_start(
        &mut self,
        slot_idx: usize,
        header: AnthropicSseContentBlock,
    ) -> Option<ToolCallChunk> {
        let is_tool_use = header.kind == "tool_use";
        let resolved_id = if is_tool_use {
            let candidate = header.id.unwrap_or_default();
            if candidate.is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                candidate
            }
        } else {
            String::new()
        };
        let resolved_name = if is_tool_use {
            header.name.unwrap_or_default()
        } else {
            String::new()
        };
        let ordinal = if is_tool_use { self.allocate_tool_ordinal() } else { 0 };
        self.last_block_is_tool_use = is_tool_use;
        let _ = header.text;

        self.blocks.insert(
            slot_idx,
            AnthropicBlockState {
                kind: header.kind,
                tool_id: resolved_id.clone(),
                tool_name: resolved_name.clone(),
                tool_args: String::new(),
                tool_order: ordinal,
            },
        );

        if !is_tool_use || resolved_name.is_empty() {
            return None;
        }
        Some(ToolCallChunk::streaming_delta(resolved_id, resolved_name, "", ordinal))
    }

    pub(super) fn on_content_block_delta(&mut self, slot_idx: usize, delta: AnthropicSseDelta) -> Option<DeltaOutcome> {
        match delta.kind.as_str() {
            "text_delta" => {
                let prose = delta.text.unwrap_or_default();
                (!prose.is_empty()).then_some(DeltaOutcome::Text(prose))
            }
            "thinking_delta" => {
                let thought = delta.thinking.or(delta.text).unwrap_or_default();
                (!thought.is_empty()).then_some(DeltaOutcome::Reasoning(thought))
            }
            "input_json_delta" => {
                let fragment = delta.partial_json.unwrap_or_default();
                let active = self.blocks.get_mut(&slot_idx)?;
                if active.kind != "tool_use" || active.tool_name.is_empty() {
                    return None;
                }
                active.tool_args.push_str(&fragment);
                Some(DeltaOutcome::ToolDelta(ToolCallChunk {
                    id: active.tool_id.clone(),
                    name: active.tool_name.clone(),
                    args: String::new(),
                    index: active.tool_order,
                    arguments_delta: Some(fragment),
                    status: ToolCallChunkStatus::Streaming,
                }))
            }
            _ => None,
        }
    }

    pub(super) fn on_content_block_stop(&mut self, slot_idx: usize) -> Option<ToolCallChunk> {
        let finished = self.blocks.remove(&slot_idx)?;
        if finished.kind != "tool_use" || finished.tool_name.is_empty() {
            return None;
        }
        let complete_args = if finished.tool_args.is_empty() {
            "{}".to_string()
        } else {
            finished.tool_args
        };
        Some(ToolCallChunk {
            id: finished.tool_id,
            name: finished.tool_name,
            args: complete_args,
            index: finished.tool_order,
            arguments_delta: None,
            status: ToolCallChunkStatus::Completed,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeltaOutcome {
    Text(String),
    Reasoning(String),
    ToolDelta(ToolCallChunk),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AnthropicEvent {
    MessageStart(AnthropicUsage, Option<String>),
    MessageDelta(AnthropicUsage, Option<String>),
    BlockStart(usize, AnthropicSseContentBlock),
    BlockDelta(usize, AnthropicSseDelta),
    BlockStop(usize),
    MessageStop,
    Other,
}

#[derive(Debug, Default, Deserialize)]
struct SseMessageStartEnvelope {
    #[serde(default)]
    message: SseMessageStartInner,
}

#[derive(Debug, Default, Deserialize)]
struct SseMessageStartInner {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
}

#[derive(Debug, Default, Deserialize)]
struct SseMessageDeltaEnvelope {
    #[serde(default)]
    delta: SseMessageDeltaInner,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
}

#[derive(Debug, Default, Deserialize)]
struct SseMessageDeltaInner {
    #[serde(default)]
    stop_reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct SseErrorEnvelope {
    #[serde(default)]
    error: SseErrorInner,
}

#[derive(Debug, Default, Deserialize)]
struct SseErrorInner {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
struct SseBlockStartEnvelope {
    index: usize,
    content_block: AnthropicSseContentBlock,
}

#[derive(Debug, Deserialize)]
struct SseBlockDeltaEnvelope {
    index: usize,
    delta: AnthropicSseDelta,
}

#[derive(Debug, Deserialize)]
struct SseBlockStopEnvelope {
    index: usize,
}

/// Classify abnormal stop reasons when the final content block was a `tool_use`.
///
/// Phrases intentionally avoid raw `max_tokens` / `context_window` tokens so
/// truncated tool-call failures never falsely trigger context-overflow compaction.
fn abnormal_tool_stop_reason(raw_reason: &str) -> Option<String> {
    match raw_reason {
        "tool_use" | "end_turn" | "stop_sequence" => None,
        "max_tokens" => Some("the output cap was reached".to_string()),
        "model_context_window_exceeded" => Some("the model ran out of room".to_string()),
        "refusal" => Some("the model refused".to_string()),
        other => {
            let safe_label: String = other
                .chars()
                .filter(|ch| ch.is_ascii_lowercase() || *ch == '_')
                .take(40)
                .collect();
            Some(format!("stop reason {safe_label}"))
        }
    }
}

/// Decode a single blank-line-delimited Anthropic SSE record into an [`AnthropicEvent`].
pub(super) fn parse_anthropic_sse_record(raw_record: &str) -> StreamResult<Option<AnthropicEvent>> {
    let mut ev_tag: Option<&str> = None;
    let mut json_payload = String::new();

    for raw_line in raw_record.lines() {
        let clean = raw_line.trim_end_matches('\r');
        if clean.is_empty() || clean.starts_with(':') {
            continue;
        }
        if let Some(after_event) = clean.strip_prefix("event:") {
            ev_tag = Some(after_event.trim());
            continue;
        }
        if let Some(after_data) = clean.strip_prefix("data:") {
            if !json_payload.is_empty() {
                json_payload.push('\n');
            }
            json_payload.push_str(after_data.trim());
        }
    }

    if json_payload.is_empty() {
        return Ok(None);
    }

    match ev_tag.unwrap_or_default() {
        "message_start" => {
            let decoded: SseMessageStartEnvelope = serde_json::from_str(&json_payload).unwrap_or_default();
            let clean_id = decoded.message.id.as_deref().and_then(sanitize_provider_response_id);
            Ok(Some(AnthropicEvent::MessageStart(
                decoded.message.usage.unwrap_or_default(),
                clean_id,
            )))
        }
        "message_delta" => {
            let decoded: SseMessageDeltaEnvelope = serde_json::from_str(&json_payload).unwrap_or_default();
            Ok(Some(AnthropicEvent::MessageDelta(
                decoded.usage.unwrap_or_default(),
                decoded.delta.stop_reason,
            )))
        }
        "content_block_start" => {
            let decoded: SseBlockStartEnvelope = serde_json::from_str(&json_payload).map_err(StreamError::Json)?;
            Ok(Some(AnthropicEvent::BlockStart(decoded.index, decoded.content_block)))
        }
        "content_block_delta" => {
            let decoded: SseBlockDeltaEnvelope = serde_json::from_str(&json_payload).map_err(StreamError::Json)?;
            Ok(Some(AnthropicEvent::BlockDelta(decoded.index, decoded.delta)))
        }
        "content_block_stop" => {
            let decoded: SseBlockStopEnvelope = serde_json::from_str(&json_payload).map_err(StreamError::Json)?;
            Ok(Some(AnthropicEvent::BlockStop(decoded.index)))
        }
        "message_stop" => Ok(Some(AnthropicEvent::MessageStop)),
        "error" => {
            let decoded: SseErrorEnvelope = serde_json::from_str(&json_payload).unwrap_or_default();
            let err_kind = if decoded.error.kind.is_empty() {
                "unknown_error"
            } else {
                decoded.error.kind.as_str()
            };
            let clipped_msg: String = decoded.error.message.chars().take(300).collect();
            Err(StreamError::Provider(format!(
                "Anthropic stream error ({err_kind}): {clipped_msg}"
            )))
        }
        _ => Ok(Some(AnthropicEvent::Other)),
    }
}

pub(super) async fn pump_anthropic_sse_response(
    http_resp: reqwest::Response,
    estimate_tokens: bool,
    tx: tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
) {
    let header_id = response_id_from_headers(http_resp.headers());
    let mut wire_id: Option<String> = None;
    let mut block_machine = AnthropicStreamState::default();
    let mut cumulative_usage = AnthropicUsage::default();
    let mut observed_usage = false;
    let mut observed_stop_reason = false;
    let mut watched_bytes = crate::providers::liveness::watch(
        http_resp,
        STREAM_DECODER_LABEL,
        crate::providers::liveness::Framing::Sse,
    );
    let mut sse_buf = String::new();
    let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
    let mut streamed_chars: usize = 0;
    let mut final_emitted = false;

    'stream_loop: loop {
        let next_item = tokio::select! {
            () = tx.closed() => return,
            item = watched_bytes.next() => item,
        };
        let Some(bytes_res) = next_item else {
            break 'stream_loop;
        };
        let raw_bytes = match bytes_res {
            Ok(chunk) => chunk,
            Err(err) => {
                let _ = tx.send(Err(err)).await;
                return;
            }
        };
        if let Err(err) = decoder.push(&raw_bytes, &mut sse_buf) {
            let _ = tx.send(Err(err)).await;
            return;
        }

        while let Some(sep_idx) = sse_buf.find("\n\n") {
            let frame_text: String = sse_buf.drain(..sep_idx + 2).collect();
            let ev = match parse_anthropic_sse_record(&frame_text) {
                Ok(Some(parsed)) => parsed,
                Ok(None) => continue,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };

            match ev {
                AnthropicEvent::MessageStart(start_usage, msg_id) => {
                    if wire_id.is_none() && msg_id.is_some() {
                        wire_id = msg_id;
                    }
                    if start_usage.has_any_tokens() {
                        observed_usage = true;
                        cumulative_usage.merge_from(start_usage);
                    }
                }
                AnthropicEvent::MessageDelta(delta_usage, stop_reason) => {
                    observed_stop_reason |= stop_reason.is_some();
                    if block_machine.last_block_is_tool_use
                        && let Some(explanation) = stop_reason.as_deref().and_then(abnormal_tool_stop_reason)
                    {
                        let _ = tx
                            .send(Err(StreamError::Provider(format!(
                                "Anthropic ended the message inside a tool call ({explanation}); the call's \
                                 arguments are incomplete and it was not run"
                            ))))
                            .await;
                        return;
                    }
                    if delta_usage.has_any_tokens() {
                        observed_usage = true;
                        cumulative_usage.merge_from(delta_usage);
                    }
                }
                AnthropicEvent::BlockStart(slot_idx, block_meta) => {
                    if let Some(opening_chunk) = block_machine.on_content_block_start(slot_idx, block_meta)
                        && tx
                            .send(Ok(StreamChunk::tool_call_chunk(vec![opening_chunk])))
                            .await
                            .is_err()
                    {
                        return;
                    }
                }
                AnthropicEvent::BlockDelta(slot_idx, delta_payload) => {
                    if let Some(outcome) = block_machine.on_content_block_delta(slot_idx, delta_payload) {
                        let out_chunk = match outcome {
                            DeltaOutcome::Text(prose) => {
                                streamed_chars = streamed_chars.saturating_add(prose.chars().count());
                                let mut chunk = StreamChunk::delta(prose);
                                if estimate_tokens {
                                    chunk = chunk.with_token_estimate();
                                }
                                chunk
                            }
                            DeltaOutcome::Reasoning(thought) => {
                                streamed_chars = streamed_chars.saturating_add(thought.chars().count());
                                let mut chunk = StreamChunk::reasoning_delta(thought);
                                if estimate_tokens {
                                    chunk = chunk.with_token_estimate();
                                }
                                chunk
                            }
                            DeltaOutcome::ToolDelta(tool_delta) => StreamChunk::tool_call_chunk(vec![tool_delta]),
                        };
                        if tx.send(Ok(out_chunk)).await.is_err() {
                            return;
                        }
                    }
                }
                AnthropicEvent::BlockStop(slot_idx) => {
                    if let Some(completed_tool) = block_machine.on_content_block_stop(slot_idx)
                        && tx
                            .send(Ok(StreamChunk::tool_call_chunk(vec![completed_tool])))
                            .await
                            .is_err()
                    {
                        return;
                    }
                }
                AnthropicEvent::MessageStop => {
                    if !observed_stop_reason && block_machine.last_block_is_tool_use {
                        let _ = tx
                            .send(Err(StreamError::Provider(
                                "Anthropic ended the message inside a tool call (no stop reason); the call's \
                                 arguments are incomplete and it was not run"
                                    .to_string(),
                            )))
                            .await;
                        return;
                    }
                    if observed_usage {
                        if tx
                            .send(Ok(StreamChunk::usage(cumulative_usage.into_reported())))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    } else if streamed_chars > 0 {
                        let estimated =
                            ProviderUsageAccumulator::new().finish_or_estimate_completion_chars(streamed_chars);
                        if tx.send(Ok(StreamChunk::usage(estimated))).await.is_err() {
                            return;
                        }
                    }
                    let _ = tx
                        .send(Ok(StreamChunk::final_chunk()
                            .with_provider_response_id(wire_id.take().or_else(|| header_id.clone()))))
                        .await;
                    final_emitted = true;
                    break 'stream_loop;
                }
                AnthropicEvent::Other => {}
            }
        }
    }

    if !final_emitted {
        if let Err(err) = decoder.finish() {
            let _ = tx.send(Err(err)).await;
            return;
        }
        let _ = tx
            .send(Err(StreamError::InvalidSse(
                "Anthropic stream ended before message_stop; the response is incomplete".to_string(),
            )))
            .await;
    }
}
