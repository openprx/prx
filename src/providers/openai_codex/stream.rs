//! OpenAI Codex `/v1/responses` SSE stream and buffered payload decoders.

use super::wire::{
    ResponsesOutputItem, ResponsesResponse, carries_semantic_content, extract_responses_text, extract_tool_calls,
    first_nonempty, preserve_nonempty,
};
use crate::llm::route_decision::{TokenUsage, TokenUsageSource, sanitize_provider_response_id};
use crate::providers::traits::{StreamChunk, StreamError, StreamResult, ToolCallChunk, response_id_from_headers};
use crate::providers::utf8_stream::SseTextDecoder;
use futures_util::{StreamExt, stream};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

pub(super) const STREAM_DECODER_LABEL: &str = "OpenAI Codex";
const MAX_BUFFERED_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Default)]
pub(super) struct BufferedResponsesMeta {
    pub(super) usage: Option<TokenUsage>,
    pub(super) response_id: Option<String>,
}

fn read_event_error_detail(ev: &Value) -> Option<String> {
    match ev.get("type").and_then(Value::as_str) {
        Some("error") => first_nonempty(
            ev.get("message")
                .and_then(Value::as_str)
                .or_else(|| ev.get("code").and_then(Value::as_str))
                .or_else(|| ev.get("error").and_then(|e| e.get("message")).and_then(Value::as_str)),
        ),
        Some("response.failed") => first_nonempty(
            ev.get("response")
                .and_then(|r| r.get("error"))
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str),
        ),
        _ => None,
    }
}

fn read_done_output_item(ev: &Value) -> Option<ResponsesOutputItem> {
    if ev.get("type").and_then(Value::as_str) != Some("response.output_item.done") {
        return None;
    }
    serde_json::from_value::<ResponsesOutputItem>(ev.get("item")?.clone()).ok()
}

fn read_event_text_fragment(ev: &Value, already_saw_delta: bool) -> Option<String> {
    match ev.get("type").and_then(Value::as_str) {
        Some("response.output_text.delta") => preserve_nonempty(ev.get("delta").and_then(Value::as_str)),
        Some("response.output_text.done") if !already_saw_delta => {
            preserve_nonempty(ev.get("text").and_then(Value::as_str))
        }
        Some("response.completed" | "response.done") => ev
            .get("response")
            .and_then(|val| serde_json::from_value::<ResponsesResponse>(val.clone()).ok())
            .and_then(|parsed| extract_responses_text(&parsed)),
        _ => None,
    }
}

pub(super) fn parse_responses_stream_usage(resp_obj: &Value) -> Option<TokenUsage> {
    let usage_node = resp_obj.get("usage")?;
    let read_u32 = |opt: Option<&Value>| opt.and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());

    let prompt = read_u32(
        usage_node
            .get("input_tokens")
            .or_else(|| usage_node.get("prompt_tokens")),
    );
    let completion = read_u32(
        usage_node
            .get("output_tokens")
            .or_else(|| usage_node.get("completion_tokens")),
    );
    let total =
        read_u32(usage_node.get("total_tokens")).or_else(|| prompt.zip(completion).and_then(|(p, c)| p.checked_add(c)));
    let cached = read_u32(
        usage_node
            .pointer("/input_tokens_details/cached_tokens")
            .or_else(|| usage_node.pointer("/prompt_tokens_details/cached_tokens")),
    );
    let reasoning = read_u32(
        usage_node
            .pointer("/output_tokens_details/reasoning_tokens")
            .or_else(|| usage_node.pointer("/completion_tokens_details/reasoning_tokens")),
    );

    if prompt.is_none() && completion.is_none() && total.is_none() && cached.is_none() && reasoning.is_none() {
        return None;
    }

    Some(TokenUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: total,
        cache_creation_input_tokens: None,
        cache_read_input_tokens: cached,
        reasoning_tokens: reasoning,
        source: TokenUsageSource::Reported,
    })
}

fn read_response_id_from_value(val: &Value) -> Option<String> {
    val.get("id")
        .and_then(Value::as_str)
        .or_else(|| val.pointer("/response/id").and_then(Value::as_str))
        .and_then(sanitize_provider_response_id)
}

fn parse_sse_text_with_meta(raw_body: &str) -> anyhow::Result<(Option<ResponsesResponse>, BufferedResponsesMeta)> {
    let mut saw_delta = false;
    let mut delta_buf = String::new();
    let mut fallback_prose = None;
    let mut collected_items = Vec::new();
    let mut terminal_resp = None;
    let mut meta = BufferedResponsesMeta::default();

    let mut apply_event = |ev: Value| -> anyhow::Result<()> {
        if let Some(err_msg) = read_event_error_detail(&ev) {
            anyhow::bail!("OpenAI Codex stream error: {err_msg}");
        }
        if meta.response_id.is_none() {
            meta.response_id = read_response_id_from_value(&ev);
        }
        if let Some(item) = read_done_output_item(&ev) {
            collected_items.push(item);
        }
        if matches!(
            ev.get("type").and_then(Value::as_str),
            Some("response.completed" | "response.done")
        ) && let Some(resp_val) = ev.get("response")
        {
            if meta.usage.is_none() {
                meta.usage = parse_responses_stream_usage(resp_val);
            }
            if let Ok(decoded) = serde_json::from_value::<ResponsesResponse>(resp_val.clone()) {
                terminal_resp = Some(decoded);
            }
        }
        if let Some(fragment) = read_event_text_fragment(&ev, saw_delta) {
            if ev.get("type").and_then(Value::as_str) == Some("response.output_text.delta") {
                saw_delta = true;
                delta_buf.push_str(&fragment);
            } else if fallback_prose.is_none() {
                fallback_prose = Some(fragment);
            }
        }
        Ok(())
    };

    let mut apply_frame = |frame: &str| -> anyhow::Result<()> {
        let data_rows: Vec<&str> = frame
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim)
            .collect();
        if data_rows.is_empty() {
            return Ok(());
        }

        let joined = data_rows.join("\n");
        let trimmed = joined.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }

        if let Ok(ev) = serde_json::from_str::<Value>(trimmed) {
            return apply_event(ev);
        }

        for row in data_rows {
            if row.is_empty() || row == "[DONE]" {
                continue;
            }
            match serde_json::from_str::<Value>(row) {
                Ok(ev) => apply_event(ev)?,
                Err(_) => tracing::warn!(
                    "OpenAI Codex provider_response_parse_warning kind=malformed_sse_data_line line={}",
                    crate::providers::sanitize_api_error(row)
                ),
            }
        }
        Ok(())
    };

    let mut remaining = raw_body;
    while let Some(sep) = remaining.find("\n\n") {
        let (head, tail) = remaining.split_at(sep);
        apply_frame(head)?;
        remaining = tail.get(2..).unwrap_or_default();
    }
    if !remaining.trim().is_empty() {
        apply_frame(remaining)?;
    }

    if let Some(mut resp) = terminal_resp {
        if resp.output.is_empty() && !collected_items.is_empty() {
            resp.output = collected_items;
        }
        if resp.output_text.is_none() {
            resp.output_text = if saw_delta {
                preserve_nonempty(Some(&delta_buf))
            } else {
                fallback_prose
            };
        }
        if !carries_semantic_content(&resp) {
            return Ok((None, meta));
        }
        return Ok((Some(resp), meta));
    }

    let assembled_text = if saw_delta {
        preserve_nonempty(Some(&delta_buf))
    } else {
        fallback_prose
    };
    if assembled_text.is_none() && collected_items.is_empty() {
        return Ok((None, meta));
    }

    Ok((
        Some(ResponsesResponse {
            output: collected_items,
            output_text: assembled_text,
        }),
        meta,
    ))
}

#[cfg(test)]
pub(super) fn parse_sse_text(raw_body: &str) -> anyhow::Result<Option<ResponsesResponse>> {
    Ok(parse_sse_text_with_meta(raw_body)?.0)
}

pub(super) fn contains_done_event(raw: &str) -> bool {
    raw.lines()
        .map(str::trim)
        .any(|line| matches!(line, "data: [DONE]" | "data:[DONE]"))
}

pub(super) fn contains_terminal_response_event(raw: &str) -> bool {
    let is_terminal = |ev: &Value| {
        matches!(
            ev.get("type").and_then(Value::as_str),
            Some("response.completed" | "response.done" | "response.failed" | "error")
        )
    };

    raw.split("\n\n").any(|frame| {
        let rows: Vec<&str> = frame
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("data:"))
            .map(str::trim)
            .collect();
        let combined = rows.join("\n");
        if combined.is_empty() || combined == "[DONE]" {
            return false;
        }
        if let Ok(ev) = serde_json::from_str::<Value>(&combined) {
            return is_terminal(&ev);
        }
        rows.into_iter().any(|row| {
            !row.is_empty()
                && row != "[DONE]"
                && serde_json::from_str::<Value>(row)
                    .ok()
                    .as_ref()
                    .is_some_and(is_terminal)
        })
    })
}

fn item_to_tool_chunks(item: ResponsesOutputItem, reverse_names: &HashMap<String, String>) -> Vec<ToolCallChunk> {
    let wrapper = ResponsesResponse {
        output: vec![item],
        output_text: None,
    };
    extract_tool_calls(&wrapper, reverse_names)
        .into_iter()
        .enumerate()
        .map(|(idx, tc)| ToolCallChunk::new(tc.id, tc.name, tc.arguments, idx))
        .collect()
}

async fn emit_maybe_counted(
    tx: &tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
    mut chunk: StreamChunk,
    estimate_tokens: bool,
) -> bool {
    if estimate_tokens {
        chunk = chunk.with_token_estimate();
    }
    tx.send(Ok(chunk)).await.is_ok()
}

pub(super) async fn process_responses_stream_event(
    ev: Value,
    tx: &tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
    saw_delta: &mut bool,
    estimate_tokens: bool,
    reverse_names: &HashMap<String, String>,
) -> bool {
    if let Some(err_msg) = read_event_error_detail(&ev) {
        let _ = tx
            .send(Err(StreamError::Provider(format!(
                "OpenAI Codex stream error: {}",
                crate::providers::sanitize_api_error(&err_msg)
            ))))
            .await;
        return true;
    }

    if let Some(item) = read_done_output_item(&ev) {
        let tool_chunks = item_to_tool_chunks(item, reverse_names);
        if !tool_chunks.is_empty() && tx.send(Ok(StreamChunk::tool_call_chunk(tool_chunks))).await.is_err() {
            return true;
        }
    }

    match ev.get("type").and_then(Value::as_str) {
        Some("response.output_text.delta") => {
            if let Some(prose) = preserve_nonempty(ev.get("delta").and_then(Value::as_str)) {
                *saw_delta = true;
                if !emit_maybe_counted(tx, StreamChunk::delta(prose), estimate_tokens).await {
                    return true;
                }
            }
        }
        Some("response.output_text.done") if !*saw_delta => {
            if let Some(prose) = preserve_nonempty(ev.get("text").and_then(Value::as_str))
                && !emit_maybe_counted(tx, StreamChunk::delta(prose), estimate_tokens).await
            {
                return true;
            }
        }
        Some(tag) if tag.contains("reasoning") && tag.ends_with(".delta") => {
            if let Some(thought) = preserve_nonempty(ev.get("delta").and_then(Value::as_str))
                && !emit_maybe_counted(tx, StreamChunk::reasoning_delta(thought), estimate_tokens).await
            {
                return true;
            }
        }
        Some("response.completed" | "response.done") => {
            let mut resp_id = None;
            if let Some(resp_obj) = ev.get("response") {
                resp_id = read_response_id_from_value(resp_obj);
                if !*saw_delta
                    && let Ok(parsed) = serde_json::from_value::<ResponsesResponse>(resp_obj.clone())
                    && let Some(prose) = extract_responses_text(&parsed)
                    && !emit_maybe_counted(tx, StreamChunk::delta(prose), estimate_tokens).await
                {
                    return true;
                }
                if let Some(usage) = parse_responses_stream_usage(resp_obj)
                    && tx.send(Ok(StreamChunk::usage(usage))).await.is_err()
                {
                    return true;
                }
            }
            let _ = tx
                .send(Ok(StreamChunk::final_chunk().with_provider_response_id(resp_id)))
                .await;
            return true;
        }
        _ => {}
    }

    false
}

pub(super) async fn process_responses_stream_block(
    frame: &str,
    tx: &tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
    saw_delta: &mut bool,
    estimate_tokens: bool,
    reverse_names: &HashMap<String, String>,
) -> bool {
    let rows: Vec<&str> = frame
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("data:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if rows.is_empty() {
        return false;
    }

    let combined = rows.join("\n");
    if combined == "[DONE]" {
        let _ = tx.send(Ok(StreamChunk::final_chunk())).await;
        return true;
    }

    if let Ok(ev) = serde_json::from_str::<Value>(&combined) {
        return process_responses_stream_event(ev, tx, saw_delta, estimate_tokens, reverse_names).await;
    }

    for row in rows {
        if row == "[DONE]" {
            let _ = tx.send(Ok(StreamChunk::final_chunk())).await;
            return true;
        }
        match serde_json::from_str::<Value>(row) {
            Ok(ev) => {
                if process_responses_stream_event(ev, tx, saw_delta, estimate_tokens, reverse_names).await {
                    return true;
                }
            }
            Err(err) => {
                let _ = tx
                    .send(Err(StreamError::InvalidSse(format!(
                        "Invalid OpenAI Codex stream JSON: {err}"
                    ))))
                    .await;
                return true;
            }
        }
    }

    false
}

pub(super) fn responses_stream_to_chunks(
    http_resp: reqwest::Response,
    idle_timeout: Duration,
    estimate_tokens: bool,
    reverse_names: HashMap<String, String>,
) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(100);
    let header_id = response_id_from_headers(http_resp.headers());

    crate::providers::parameter_capture::spawn(async move {
        let mut net_stream = http_resp.bytes_stream();
        let mut sse_buf = String::new();
        let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
        let mut saw_delta = false;
        let mut terminated = false;

        while let Some(timed) = tokio::time::timeout(idle_timeout, net_stream.next()).await.transpose() {
            let next_res = match timed {
                Ok(res) => res,
                Err(_) => {
                    let _ = tx
                        .send(Err(crate::providers::liveness::stall_error(
                            STREAM_DECODER_LABEL,
                            idle_timeout,
                        )))
                        .await;
                    return;
                }
            };

            let raw_bytes = match next_res {
                Ok(b) => b,
                Err(err) => {
                    let _ = tx.send(Err(StreamError::from(err))).await;
                    return;
                }
            };

            if let Err(err) = decoder.push(&raw_bytes, &mut sse_buf) {
                let _ = tx.send(Err(err)).await;
                return;
            }

            while let Some(boundary) = sse_buf.find("\n\n") {
                let frame: String = sse_buf.drain(..boundary + 2).collect();
                terminated =
                    process_responses_stream_block(&frame, &tx, &mut saw_delta, estimate_tokens, &reverse_names).await;
                if terminated {
                    return;
                }
            }
        }

        if let Err(err) = decoder.finish() {
            let _ = tx.send(Err(err)).await;
            return;
        }

        if !sse_buf.trim().is_empty() {
            terminated =
                process_responses_stream_block(&sse_buf, &tx, &mut saw_delta, estimate_tokens, &reverse_names).await;
        }
        if !terminated {
            let _ = tx
                .send(Ok(StreamChunk::final_chunk().with_provider_response_id(header_id)))
                .await;
        }
    });

    stream::unfold(rx, |mut receiver| async move {
        receiver.recv().await.map(|item| (item, receiver))
    })
    .boxed()
}

fn lower_content_type_label(raw: Option<&str>) -> String {
    first_nonempty(raw)
        .map(|val| val.to_ascii_lowercase())
        .unwrap_or_else(|| "unknown".to_string())
}

fn parse_json_with_meta(raw_body: &str) -> Result<(ResponsesResponse, BufferedResponsesMeta), serde_json::Error> {
    let val: Value = serde_json::from_str(raw_body)?;
    let meta = BufferedResponsesMeta {
        usage: parse_responses_stream_usage(&val),
        response_id: read_response_id_from_value(&val),
    };
    let parsed: ResponsesResponse = serde_json::from_value(val)?;
    Ok((parsed, meta))
}

pub(super) fn decode_responses_payload_with_meta(
    raw_body: &str,
    content_type: Option<&str>,
) -> anyhow::Result<(ResponsesResponse, BufferedResponsesMeta)> {
    let ct_label = lower_content_type_label(content_type);
    let leading = raw_body.trim_start();
    let sse_hint =
        ct_label.contains("text/event-stream") || leading.starts_with("event:") || leading.starts_with("data:");
    let json_hint = ct_label.contains("application/json") || leading.starts_with('{') || leading.starts_with('[');

    if sse_hint {
        let (opt_resp, meta) = parse_sse_text_with_meta(raw_body)?;
        if let Some(resp) = opt_resp
            && carries_semantic_content(&resp)
        {
            return Ok((resp, meta));
        }
    }

    if json_hint {
        let (parsed, meta) = parse_json_with_meta(raw_body).map_err(|err| {
            anyhow::anyhow!(
                "OpenAI Codex provider_response_parse_error kind=malformed_json content_type={ct_label} detail={}",
                crate::providers::sanitize_api_error(&err.to_string())
            )
        })?;
        if carries_semantic_content(&parsed) {
            return Ok((parsed, meta));
        }
    }

    if !sse_hint {
        let (opt_resp, meta) = parse_sse_text_with_meta(raw_body)?;
        if let Some(resp) = opt_resp
            && carries_semantic_content(&resp)
        {
            return Ok((resp, meta));
        }
    }

    if !json_hint
        && let Ok((parsed, meta)) = parse_json_with_meta(raw_body)
        && carries_semantic_content(&parsed)
    {
        return Ok((parsed, meta));
    }

    Err(anyhow::anyhow!(
        "OpenAI Codex provider_response_parse_error kind=empty_or_unsupported_payload content_type={ct_label} body_len={}",
        raw_body.len()
    ))
}

#[cfg(test)]
pub(super) fn decode_responses_payload(
    raw_body: &str,
    content_type: Option<&str>,
) -> anyhow::Result<ResponsesResponse> {
    Ok(decode_responses_payload_with_meta(raw_body, content_type)?.0)
}

pub(super) async fn decode_responses_body_with_meta(
    http_resp: reqwest::Response,
    idle_timeout: Duration,
) -> anyhow::Result<(ResponsesResponse, BufferedResponsesMeta)> {
    let header_id = response_id_from_headers(http_resp.headers());
    let raw_ct = http_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|val| val.to_str().ok())
        .map(str::to_owned);
    let ct_label = lower_content_type_label(raw_ct.as_deref());
    let header_marks_sse = ct_label.contains("text/event-stream");

    let mut net_stream = http_resp.bytes_stream();
    let mut accumulated = Vec::new();

    loop {
        let step = tokio::time::timeout(idle_timeout, net_stream.next())
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "OpenAI Codex provider_response_timeout kind=stream_idle_timeout timeout_ms={} content_type={ct_label}",
                    idle_timeout.as_millis()
                )
            })?;

        match step {
            Some(Ok(bytes)) => {
                accumulated.extend_from_slice(&bytes);
                if accumulated.len() > MAX_BUFFERED_RESPONSE_BYTES {
                    anyhow::bail!(
                        "OpenAI Codex provider_response_parse_error kind=payload_too_large content_type={ct_label} body_len={}",
                        accumulated.len()
                    );
                }

                let view = String::from_utf8_lossy(&accumulated);
                let body_marks_sse = view.starts_with("data:") || view.contains("\ndata:") || view.contains("\nevent:");
                if (header_marks_sse || body_marks_sse)
                    && (contains_done_event(&view) || contains_terminal_response_event(&view))
                {
                    break;
                }
            }
            Some(Err(err)) => {
                anyhow::bail!(
                    "OpenAI Codex provider_response_parse_error kind=body_read_failed content_type={ct_label} detail={}",
                    crate::providers::sanitize_api_error(&err.to_string())
                );
            }
            None => break,
        }
    }

    let body_text = String::from_utf8_lossy(&accumulated).into_owned();
    let (decoded, mut meta) = decode_responses_payload_with_meta(&body_text, raw_ct.as_deref())?;
    if meta.response_id.is_none() {
        meta.response_id = header_id;
    }
    Ok((decoded, meta))
}
