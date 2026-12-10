//! Gemini `?alt=sse` streaming frame parser and chunk pump.

use super::wire::{GenerateContentResponse, encode_gemini_call_id, extract_gemini_usage};
use crate::llm::route_decision::sanitize_provider_response_id;
use crate::providers::traits::{
    StreamChunk, StreamError, StreamResult, ToolCallChunk, ToolCallChunkStatus, response_id_from_headers,
};
use crate::providers::utf8_stream::SseTextDecoder;
use futures_util::StreamExt;

pub(super) const STREAM_DECODER_LABEL: &str = "Gemini";

/// Decode a single blank-line-delimited SSE record into a [`GenerateContentResponse`].
pub(super) fn parse_gemini_sse_record(raw_record: &str) -> StreamResult<Option<GenerateContentResponse>> {
    let mut payloads: Vec<&str> = Vec::new();
    for raw_line in raw_record.split('\n') {
        let trimmed_cr = raw_line.trim_end_matches('\r');
        if trimmed_cr.is_empty() || trimmed_cr.starts_with(':') {
            continue;
        }
        if let Some(after_tag) = trimmed_cr.strip_prefix("data:") {
            payloads.push(after_tag.trim_start());
        }
    }

    if payloads.is_empty() {
        return Ok(None);
    }
    let joined = payloads.join("\n");
    if joined == "[DONE]" {
        return Ok(None);
    }

    serde_json::from_str::<GenerateContentResponse>(&joined)
        .map(Some)
        .map_err(|err| StreamError::InvalidSse(format!("gemini SSE json: {err}")))
}

/// Convert one decoded Gemini SSE payload into ordered [`StreamChunk`] items.
pub(super) fn drain_gemini_chunk(
    envelope: GenerateContentResponse,
    next_tool_index: &mut usize,
    estimate_tokens: bool,
) -> StreamResult<Vec<StreamChunk>> {
    let unpacked = envelope.into_effective_response();
    if let Some(api_err) = unpacked.error {
        return Err(StreamError::Provider(format!(
            "Gemini stream error: {}",
            crate::providers::sanitize_api_error(&api_err.message)
        )));
    }

    let reported_usage = extract_gemini_usage(unpacked.usage_metadata.as_ref());
    let mut emitted = Vec::new();

    if let Some(candidates) = unpacked.candidates {
        for cand in candidates {
            for part in cand.content.parts {
                if let Some(prose) = part.text
                    && !prose.is_empty()
                {
                    let mut delta_chunk = StreamChunk::delta(prose);
                    if estimate_tokens {
                        delta_chunk = delta_chunk.with_token_estimate();
                    }
                    emitted.push(delta_chunk);
                }

                if let Some(fc) = part.function_call {
                    let fn_name = fc.name.unwrap_or_default();
                    if fn_name.is_empty() {
                        continue;
                    }
                    let encoded_args = fc.args.map_or_else(
                        || "{}".to_string(),
                        |val| serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_string()),
                    );
                    let call_id = encode_gemini_call_id(part.thought_signature.as_deref());
                    let order = *next_tool_index;
                    *next_tool_index = next_tool_index.saturating_add(1);

                    emitted.push(StreamChunk::tool_call_chunk(vec![ToolCallChunk {
                        id: call_id,
                        name: fn_name,
                        args: encoded_args,
                        index: order,
                        arguments_delta: None,
                        status: ToolCallChunkStatus::Completed,
                    }]));
                }
            }
        }
    }

    if let Some(usage) = reported_usage {
        emitted.push(StreamChunk::usage(usage));
    }

    Ok(emitted)
}

/// Pump an active HTTP SSE response body into `tx`, stripping nothing because
/// `CallStart::send` and `liveness::watch` handle transport errors cleanly.
pub(super) async fn pump_gemini_sse_response(
    http_resp: reqwest::Response,
    estimate_tokens: bool,
    tx: tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
) {
    let header_id = response_id_from_headers(http_resp.headers());
    let mut wire_response_id: Option<String> = None;
    let mut next_tool_index: usize = 0;
    let mut watched_bytes = crate::providers::liveness::watch(
        http_resp,
        STREAM_DECODER_LABEL,
        crate::providers::liveness::Framing::Sse,
    );
    let mut sse_buffer = String::new();
    let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);

    'pump: while let Some(next_item) = tokio::select! {
        () = tx.closed() => return,
        item = watched_bytes.next() => item,
    } {
        let raw_bytes = match next_item {
            Ok(chunk) => chunk,
            Err(err) => {
                let _ = tx.send(Err(err)).await;
                return;
            }
        };

        if let Err(err) = decoder.push(&raw_bytes, &mut sse_buffer) {
            let _ = tx.send(Err(err)).await;
            return;
        }

        while let Some(boundary) = sse_buffer.find("\n\n") {
            let frame_text: String = sse_buffer.drain(..boundary + 2).collect();
            let decoded = match parse_gemini_sse_record(&frame_text) {
                Ok(Some(resp)) => resp,
                Ok(None) => continue,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };

            if wire_response_id.is_none() {
                wire_response_id = decoded
                    .response
                    .as_deref()
                    .and_then(|inner| inner.response_id.as_deref())
                    .or(decoded.response_id.as_deref())
                    .and_then(sanitize_provider_response_id);
            }

            let chunks = match drain_gemini_chunk(decoded, &mut next_tool_index, estimate_tokens) {
                Ok(items) => items,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };

            for chunk in chunks {
                if tx.send(Ok(chunk)).await.is_err() {
                    break 'pump;
                }
            }
        }
    }

    if let Err(err) = decoder.finish() {
        let _ = tx.send(Err(err)).await;
        return;
    }

    let final_id = wire_response_id.or(header_id);
    let _ = tx
        .send(Ok(StreamChunk::final_chunk().with_provider_response_id(final_id)))
        .await;
}
