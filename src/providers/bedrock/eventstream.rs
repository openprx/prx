//! AWS `application/vnd.amazon.eventstream` binary framing and ConverseStream state machine.

use super::wire::parse_bedrock_usage;
use crate::providers::traits::{StreamChunk, StreamError, StreamResult, ToolCallChunk};
use std::collections::HashMap;

const PRELUDE_BYTES: usize = 12;
const MIN_FRAME_BYTES: usize = 16;
const HEADER_TYPE_UTF8_STRING: u8 = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EventStreamMessage {
    pub(super) event_type: Option<String>,
    pub(super) message_type: Option<String>,
    pub(super) payload: Vec<u8>,
}

#[derive(Debug)]
pub(super) struct EventStreamDecode {
    pub(super) message: EventStreamMessage,
    pub(super) consumed: usize,
}

pub(super) fn eventstream_crc(slice: &[u8]) -> u32 {
    crc32fast::hash(slice)
}

fn decode_be_u32(slice: &[u8]) -> anyhow::Result<u32> {
    let bytes: [u8; 4] = slice
        .try_into()
        .map_err(|_| anyhow::anyhow!("eventstream 4-byte field out of bounds"))?;
    Ok(u32::from_be_bytes(bytes))
}

fn decode_be_u16(slice: &[u8]) -> anyhow::Result<u16> {
    let bytes: [u8; 2] = slice
        .try_into()
        .map_err(|_| anyhow::anyhow!("eventstream 2-byte field out of bounds"))?;
    Ok(u16::from_be_bytes(bytes))
}

fn read_utf8_header_value(buf: &[u8], cursor: &mut usize) -> anyhow::Result<String> {
    let len_slice = buf
        .get(*cursor..*cursor + 2)
        .ok_or_else(|| anyhow::anyhow!("truncated eventstream string header length"))?;
    let byte_len = usize::from(decode_be_u16(len_slice)?);
    *cursor += 2;

    let raw_str = buf
        .get(*cursor..*cursor + byte_len)
        .ok_or_else(|| anyhow::anyhow!("truncated eventstream string header payload"))?;
    let text = std::str::from_utf8(raw_str)
        .map_err(|err| anyhow::anyhow!("malformed UTF-8 in eventstream header value: {err}"))?
        .to_owned();
    *cursor += byte_len;
    Ok(text)
}

fn advance_over_header_value(buf: &[u8], cursor: &mut usize, tag: u8) -> anyhow::Result<()> {
    let skip_bytes = match tag {
        0 | 1 => 0,
        2 => 1,
        3 => 2,
        4 => 4,
        5 | 8 => 8,
        6 | 7 => {
            let len_slice = buf
                .get(*cursor..*cursor + 2)
                .ok_or_else(|| anyhow::anyhow!("truncated eventstream variable-length header"))?;
            let var_len = usize::from(decode_be_u16(len_slice)?);
            *cursor += 2;
            var_len
        }
        9 => 16,
        unknown => anyhow::bail!("unsupported eventstream header tag {unknown}"),
    };

    if buf.len().saturating_sub(*cursor) < skip_bytes {
        anyhow::bail!("truncated eventstream header body");
    }
    *cursor += skip_bytes;
    Ok(())
}

fn decode_frame_headers(header_block: &[u8]) -> anyhow::Result<(Option<String>, Option<String>)> {
    let mut cursor = 0usize;
    let mut ev_kind = None;
    let mut msg_kind = None;

    while cursor < header_block.len() {
        let name_len = usize::from(
            *header_block
                .get(cursor)
                .ok_or_else(|| anyhow::anyhow!("truncated eventstream header name length"))?,
        );
        cursor += 1;

        let name_raw = header_block
            .get(cursor..cursor + name_len)
            .ok_or_else(|| anyhow::anyhow!("truncated eventstream header name"))?;
        let name = std::str::from_utf8(name_raw)
            .map_err(|err| anyhow::anyhow!("malformed UTF-8 in eventstream header name: {err}"))?;
        cursor += name_len;

        let value_tag = *header_block
            .get(cursor)
            .ok_or_else(|| anyhow::anyhow!("truncated eventstream header type tag"))?;
        cursor += 1;

        if value_tag == HEADER_TYPE_UTF8_STRING && matches!(name, ":event-type" | ":message-type") {
            let parsed = read_utf8_header_value(header_block, &mut cursor)?;
            if name == ":event-type" {
                ev_kind = Some(parsed);
            } else {
                msg_kind = Some(parsed);
            }
        } else {
            advance_over_header_value(header_block, &mut cursor, value_tag)?;
        }
    }

    Ok((ev_kind, msg_kind))
}

/// Attempt to decode one complete AWS binary event-stream frame from `buf`.
///
/// Returns `Ok(None)` when additional network bytes are required to complete the frame.
pub(super) fn try_parse_eventstream_message(buf: &[u8]) -> anyhow::Result<Option<EventStreamDecode>> {
    if buf.len() < PRELUDE_BYTES {
        return Ok(None);
    }

    let frame_len = decode_be_u32(
        buf.get(0..4)
            .ok_or_else(|| anyhow::anyhow!("missing eventstream total length"))?,
    )? as usize;
    let header_len = decode_be_u32(
        buf.get(4..8)
            .ok_or_else(|| anyhow::anyhow!("missing eventstream headers length"))?,
    )? as usize;

    if frame_len < MIN_FRAME_BYTES || header_len > frame_len.saturating_sub(MIN_FRAME_BYTES) {
        anyhow::bail!("invalid eventstream frame geometry");
    }
    if buf.len() < frame_len {
        return Ok(None);
    }

    let prelude_crc_wire = decode_be_u32(
        buf.get(8..12)
            .ok_or_else(|| anyhow::anyhow!("missing eventstream prelude crc"))?,
    )?;
    let prelude_crc_calc = eventstream_crc(
        buf.get(0..8)
            .ok_or_else(|| anyhow::anyhow!("missing eventstream prelude slice"))?,
    );
    if prelude_crc_wire != prelude_crc_calc {
        anyhow::bail!("eventstream prelude crc mismatch");
    }

    let trailer_offset = frame_len - 4;
    let msg_crc_wire = decode_be_u32(
        buf.get(trailer_offset..frame_len)
            .ok_or_else(|| anyhow::anyhow!("missing eventstream trailing crc"))?,
    )?;
    let msg_crc_calc = eventstream_crc(
        buf.get(0..trailer_offset)
            .ok_or_else(|| anyhow::anyhow!("missing eventstream body slice"))?,
    );
    if msg_crc_wire != msg_crc_calc {
        anyhow::bail!("eventstream message crc mismatch");
    }

    let headers_end = PRELUDE_BYTES + header_len;
    let raw_headers = buf
        .get(PRELUDE_BYTES..headers_end)
        .ok_or_else(|| anyhow::anyhow!("truncated eventstream headers"))?;
    let raw_payload = buf
        .get(headers_end..trailer_offset)
        .ok_or_else(|| anyhow::anyhow!("truncated eventstream payload"))?;
    let (event_type, message_type) = decode_frame_headers(raw_headers)?;

    Ok(Some(EventStreamDecode {
        message: EventStreamMessage {
            event_type,
            message_type,
            payload: raw_payload.to_vec(),
        },
        consumed: frame_len,
    }))
}

#[derive(Debug, Default)]
pub(super) struct InFlightBedrockTool {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) args: String,
    pub(super) order: usize,
}

#[derive(Debug, Default)]
pub(super) struct BedrockStreamState {
    pub(super) active_tools: HashMap<usize, InFlightBedrockTool>,
    next_order: usize,
}

impl BedrockStreamState {
    fn open_tool_block(&mut self, slot: usize, id: String, name: String) -> Option<ToolCallChunk> {
        if id.is_empty() || name.is_empty() {
            return None;
        }
        let assigned_order = self.next_order;
        self.next_order = self.next_order.saturating_add(1);
        self.active_tools.insert(
            slot,
            InFlightBedrockTool {
                id: id.clone(),
                name: name.clone(),
                args: String::new(),
                order: assigned_order,
            },
        );
        Some(ToolCallChunk::streaming_delta(id, name, "", assigned_order))
    }

    fn append_tool_input(&mut self, slot: usize, fragment: String) -> Option<ToolCallChunk> {
        let entry = self.active_tools.get_mut(&slot)?;
        entry.args.push_str(&fragment);
        Some(ToolCallChunk::streaming_delta(
            entry.id.clone(),
            entry.name.clone(),
            fragment,
            entry.order,
        ))
    }

    fn close_tool_block(&mut self, slot: usize) -> Option<ToolCallChunk> {
        let finished = self.active_tools.remove(&slot)?;
        Some(ToolCallChunk::new(
            finished.id,
            finished.name,
            finished.args,
            finished.order,
        ))
    }

    pub(super) fn drain_unclosed_tools(self) -> impl Iterator<Item = ToolCallChunk> {
        self.active_tools
            .into_values()
            .map(|entry| ToolCallChunk::new(entry.id, entry.name, entry.args, entry.order))
    }
}

pub(super) fn bedrock_event_error_message(kind_label: &str, raw_payload: &[u8]) -> String {
    let parsed = serde_json::from_slice::<serde_json::Value>(raw_payload).unwrap_or_default();
    let detail = parsed
        .get("message")
        .and_then(serde_json::Value::as_str)
        .or_else(|| parsed.get("Message").and_then(serde_json::Value::as_str))
        .unwrap_or("Bedrock stream error");

    format!(
        "Bedrock stream error ({}): {}",
        crate::providers::sanitize_api_error(kind_label),
        crate::providers::sanitize_api_error(detail)
    )
}

fn extract_reasoning_fragment(delta_obj: &serde_json::Value) -> Option<String> {
    let reasoning = delta_obj.get("reasoningContent")?;
    reasoning
        .get("text")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            reasoning
                .get("reasoningText")
                .and_then(|inner| inner.get("text"))
                .and_then(serde_json::Value::as_str)
        })
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn block_slot(json: &serde_json::Value) -> usize {
    json.get("contentBlockIndex")
        .and_then(serde_json::Value::as_u64)
        .and_then(|idx| usize::try_from(idx).ok())
        .unwrap_or(0)
}

/// Dispatch one decoded ConverseStream event into `tx`. Returns `true` when the stream has ended.
pub(super) async fn handle_bedrock_stream_message(
    frame: EventStreamMessage,
    state: &mut BedrockStreamState,
    tx: &tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
    count_tokens: bool,
) -> bool {
    if frame.message_type.as_deref() == Some("exception") {
        let label = frame.event_type.as_deref().unwrap_or("exception");
        let _ = tx
            .send(Err(StreamError::Provider(bedrock_event_error_message(
                label,
                &frame.payload,
            ))))
            .await;
        return true;
    }

    let Some(ev_name) = frame.event_type.as_deref() else {
        return false;
    };

    if ev_name.ends_with("Exception") {
        let _ = tx
            .send(Err(StreamError::Provider(bedrock_event_error_message(
                ev_name,
                &frame.payload,
            ))))
            .await;
        return true;
    }

    let body = match serde_json::from_slice::<serde_json::Value>(&frame.payload) {
        Ok(val) => val,
        Err(err) => {
            let _ = tx.send(Err(StreamError::Json(err))).await;
            return true;
        }
    };

    match ev_name {
        "contentBlockStart" => {
            let slot = block_slot(&body);
            if let Some(tool_meta) = body.get("start").and_then(|s| s.get("toolUse")) {
                let call_id = tool_meta
                    .get("toolUseId")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let tool_name = tool_meta
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(opened) = state.open_tool_block(slot, call_id, tool_name)
                    && tx.send(Ok(StreamChunk::tool_call_chunk(vec![opened]))).await.is_err()
                {
                    return true;
                }
            }
        }
        "contentBlockDelta" => {
            let slot = block_slot(&body);
            let Some(delta_obj) = body.get("delta") else {
                return false;
            };

            if let Some(prose) = delta_obj
                .get("text")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let mut chunk = StreamChunk::delta(prose.to_string());
                if count_tokens {
                    chunk = chunk.with_token_estimate();
                }
                if tx.send(Ok(chunk)).await.is_err() {
                    return true;
                }
            }

            if let Some(thought) = extract_reasoning_fragment(delta_obj) {
                let mut chunk = StreamChunk::reasoning_delta(thought);
                if count_tokens {
                    chunk = chunk.with_token_estimate();
                }
                if tx.send(Ok(chunk)).await.is_err() {
                    return true;
                }
            }

            if let Some(arg_piece) = delta_obj
                .get("toolUse")
                .and_then(|tu| tu.get("input"))
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                && let Some(delta_call) = state.append_tool_input(slot, arg_piece.to_string())
                && tx
                    .send(Ok(StreamChunk::tool_call_chunk(vec![delta_call])))
                    .await
                    .is_err()
            {
                return true;
            }
        }
        "contentBlockStop" => {
            let slot = block_slot(&body);
            if let Some(completed) = state.close_tool_block(slot)
                && tx
                    .send(Ok(StreamChunk::tool_call_chunk(vec![completed])))
                    .await
                    .is_err()
            {
                return true;
            }
        }
        "metadata" => {
            if let Some(usage) = parse_bedrock_usage(body.get("usage"))
                && tx.send(Ok(StreamChunk::usage(usage))).await.is_err()
            {
                return true;
            }
        }
        "messageStop" => {
            let _ = tx.send(Ok(StreamChunk::final_chunk())).await;
            return true;
        }
        _ => {}
    }

    false
}
