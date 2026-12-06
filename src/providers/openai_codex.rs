use crate::auth::AuthService;
use crate::providers::ProviderRuntimeOptions;
use crate::providers::traits::{
    ChatMessage, ChatRequest as ProviderChatRequest, ChatResponse as ProviderChatResponse, Provider, StreamChunk,
    StreamError, StreamOptions, StreamResult, ToolCall as ProviderToolCall, ToolCallChunk,
};
use crate::providers::utf8_stream::SseTextDecoder;
use crate::tools::ToolSpec;
use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

/// Provider name attached to byte-level UTF-8 decode failures on the
/// streaming path.
const STREAM_DECODER_LABEL: &str = "OpenAI Codex";

const CODEX_RESPONSES_URL: &str = "https://api.openai.com/v1/responses";
const DEFAULT_CODEX_INSTRUCTIONS: &str = "You are OpenPRX, a concise and helpful coding assistant.";
const DEFAULT_CODEX_STREAM_IDLE_TIMEOUT_SECS: u64 = 45;
const MAX_CODEX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

pub struct OpenAiCodexProvider {
    auth: AuthService,
    auth_profile_override: Option<String>,
    client: Client,
    stream_idle_timeout: Duration,
    reasoning_effort_override: Option<String>,
}

#[derive(Debug, Serialize)]
struct ResponsesRequest {
    model: String,
    input: Vec<ResponsesInputItem>,
    instructions: String,
    store: bool,
    stream: bool,
    text: ResponsesTextOptions,
    reasoning: ResponsesReasoningOptions,
    include: Vec<String>,
    tool_choice: String,
    parallel_tool_calls: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum ResponsesInputItem {
    Message {
        role: String,
        content: Vec<ResponsesInputContent>,
    },
    FunctionCall {
        #[serde(rename = "type")]
        kind: &'static str,
        call_id: String,
        name: String,
        arguments: String,
    },
    FunctionCallOutput {
        #[serde(rename = "type")]
        kind: &'static str,
        call_id: String,
        output: String,
    },
}

#[derive(Debug, Serialize)]
struct ResponsesInputContent {
    #[serde(rename = "type")]
    kind: String,
    text: String,
}

#[derive(Debug, Serialize)]
struct ResponsesTextOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    verbosity: Option<String>,
}

#[derive(Debug, Serialize)]
struct ResponsesReasoningOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    summary: String,
}

#[derive(Debug, Deserialize)]
struct ResponsesResponse {
    #[serde(default)]
    output: Vec<ResponsesOutputItem>,
    #[serde(default)]
    output_text: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum ResponsesOutputItem {
    #[serde(rename = "message")]
    Message {
        #[serde(default)]
        content: Vec<ResponsesContent>,
    },
    #[serde(rename = "function_call")]
    FunctionCall {
        #[serde(default)]
        call_id: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        arguments: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
struct ResponsesContent {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
}

impl OpenAiCodexProvider {
    pub fn new(options: &ProviderRuntimeOptions) -> Self {
        let state_dir = options.openprx_dir.clone().unwrap_or_else(default_openprx_dir);
        let auth = AuthService::new(&state_dir, options.secrets_encrypt);

        Self {
            auth,
            auth_profile_override: options.auth_profile_override.clone(),
            client: super::liveness::apply_client_policy(
                Client::builder()
                    .user_agent(crate::PRX_USER_AGENT)
                    .connect_timeout(std::time::Duration::from_secs(10)),
            )
            .build()
            .unwrap_or_else(|_| crate::prx_http_client()),
            stream_idle_timeout: resolve_stream_idle_timeout(options.codex_stream_idle_timeout_secs),
            reasoning_effort_override: options.codex_reasoning_effort.clone(),
        }
    }
}

fn default_openprx_dir() -> PathBuf {
    crate::config::default_openprx_dir().unwrap_or_else(|| PathBuf::from(".openprx"))
}

fn resolve_stream_idle_timeout(config_secs: Option<u64>) -> Duration {
    Duration::from_secs(config_secs.unwrap_or(DEFAULT_CODEX_STREAM_IDLE_TIMEOUT_SECS).max(1))
}

fn first_nonempty(text: Option<&str>) -> Option<String> {
    text.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn resolve_instructions(system_prompt: Option<&str>) -> String {
    first_nonempty(system_prompt).unwrap_or_else(|| DEFAULT_CODEX_INSTRUCTIONS.to_string())
}

fn normalize_model_id(model: &str) -> &str {
    model.rsplit('/').next().unwrap_or(model)
}

fn build_responses_input(messages: &[ChatMessage]) -> (String, Vec<ResponsesInputItem>) {
    let mut system_parts: Vec<&str> = Vec::new();
    let mut input: Vec<ResponsesInputItem> = Vec::new();

    for msg in messages {
        match msg.role.as_str() {
            "system" => system_parts.push(&msg.content),
            "user" => {
                input.push(ResponsesInputItem::Message {
                    role: "user".to_string(),
                    content: vec![ResponsesInputContent {
                        kind: "input_text".to_string(),
                        text: msg.content.clone(),
                    }],
                });
            }
            "assistant" => {
                if let Ok(value) = serde_json::from_str::<Value>(&msg.content) {
                    if let Some(tool_calls_value) = value.get("tool_calls") {
                        if let Ok(parsed_calls) =
                            serde_json::from_value::<Vec<ProviderToolCall>>(tool_calls_value.clone())
                        {
                            if let Some(text) = first_nonempty(value.get("content").and_then(Value::as_str)) {
                                input.push(ResponsesInputItem::Message {
                                    role: "assistant".to_string(),
                                    content: vec![ResponsesInputContent {
                                        kind: "output_text".to_string(),
                                        text,
                                    }],
                                });
                            }
                            for tc in parsed_calls {
                                input.push(ResponsesInputItem::FunctionCall {
                                    kind: "function_call",
                                    call_id: tc.id,
                                    name: sanitize_codex_tool_name(&tc.name),
                                    arguments: tc.arguments,
                                });
                            }
                            continue;
                        }
                    }
                }
                input.push(ResponsesInputItem::Message {
                    role: "assistant".to_string(),
                    content: vec![ResponsesInputContent {
                        kind: "output_text".to_string(),
                        text: msg.content.clone(),
                    }],
                });
            }
            "tool" => {
                if let Ok(value) = serde_json::from_str::<Value>(&msg.content) {
                    if let Some(call_id) = first_nonempty(value.get("tool_call_id").and_then(Value::as_str)) {
                        let output = value.get("content").and_then(Value::as_str).unwrap_or("").to_string();
                        input.push(ResponsesInputItem::FunctionCallOutput {
                            kind: "function_call_output",
                            call_id,
                            output,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    let instructions = if system_parts.is_empty() {
        DEFAULT_CODEX_INSTRUCTIONS.to_string()
    } else {
        system_parts.join("\n\n")
    };

    (instructions, input)
}

fn nonempty_preserve(text: Option<&str>) -> Option<String> {
    text.and_then(|value| {
        if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        }
    })
}

fn extract_responses_text(response: &ResponsesResponse) -> Option<String> {
    if let Some(text) = first_nonempty(response.output_text.as_deref()) {
        return Some(text);
    }

    for item in &response.output {
        if let ResponsesOutputItem::Message { content } = item {
            for part in content {
                if part.kind.as_deref() == Some("output_text") {
                    if let Some(text) = first_nonempty(part.text.as_deref()) {
                        return Some(text);
                    }
                }
            }
        }
    }

    for item in &response.output {
        if let ResponsesOutputItem::Message { content } = item {
            for part in content {
                if let Some(text) = first_nonempty(part.text.as_deref()) {
                    return Some(text);
                }
            }
        }
    }

    None
}

/// Lower every published tool schema to what this endpoint was declared to
/// accept, or refuse the request naming the tool that cannot be offered.
fn convert_tools(
    dialect: crate::tools::ToolSchemaDialect,
    tools: Option<&[ToolSpec]>,
) -> anyhow::Result<Option<Vec<serde_json::Value>>> {
    let Some(items) = tools else {
        return Ok(None);
    };
    let mut converted = Vec::with_capacity(items.len());
    for tool in items {
        let parameters = dialect.wire_schema(&tool.name, &tool.parameters).map_err(|error| {
            crate::providers::ProviderCapabilityError {
                provider: "openai-codex".to_string(),
                capability: "tool_schema_dialect".to_string(),
                message: error.to_string(),
            }
        })?;
        converted.push(serde_json::json!({
            "type": "function",
            "name": tool.name,
            "description": tool.description,
            "parameters": parameters,
        }));
    }
    Ok(Some(converted))
}

fn sanitize_codex_tool_name(name: &str) -> String {
    name.replace('.', "_")
}

fn sanitize_codex_tools(
    tools: Option<Vec<serde_json::Value>>,
) -> anyhow::Result<(Option<Vec<serde_json::Value>>, HashMap<String, String>)> {
    let mut tool_name_map = HashMap::new();
    let Some(items) = tools else {
        return Ok((None, tool_name_map));
    };

    let mut sanitized_items = Vec::with_capacity(items.len());
    for mut tool in items {
        let Some(obj) = tool.as_object_mut() else {
            sanitized_items.push(tool);
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            sanitized_items.push(tool);
            continue;
        };

        let sanitized = sanitize_codex_tool_name(name);
        if sanitized != name {
            tracing::warn!(
                original_tool_name = name,
                sanitized_tool_name = sanitized,
                "OpenAI Codex tool name sanitized to satisfy API pattern"
            );
            if let Some(existing) = tool_name_map.insert(sanitized.clone(), name.to_string()) {
                if existing != name {
                    anyhow::bail!(
                        "Tool name collision after sanitization: '{}' and '{}' both map to '{}'",
                        existing,
                        name,
                        sanitized
                    );
                }
            }
            obj.insert("name".to_string(), Value::String(sanitized));
        }

        sanitized_items.push(tool);
    }

    Ok((Some(sanitized_items), tool_name_map))
}

fn parse_native_tool_spec(value: serde_json::Value) -> anyhow::Result<serde_json::Value> {
    if value
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "function")
    {
        Ok(value)
    } else {
        anyhow::bail!("Invalid OpenAI Codex tool specification: expected type='function'")
    }
}

fn extract_tool_calls(response: &ResponsesResponse, tool_name_map: &HashMap<String, String>) -> Vec<ProviderToolCall> {
    response
        .output
        .iter()
        .filter_map(|item| match item {
            ResponsesOutputItem::FunctionCall {
                call_id,
                name,
                arguments,
            } => {
                let name = name.as_deref().map(str::trim)?;
                if name.is_empty() {
                    return None;
                }
                let name = tool_name_map.get(name).cloned().unwrap_or_else(|| name.to_string());
                Some(ProviderToolCall {
                    id: call_id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                    name,
                    arguments: arguments.clone().unwrap_or_else(|| "{}".to_string()),
                })
            }
            _ => None,
        })
        .collect()
}

fn has_semantic_output(response: &ResponsesResponse) -> bool {
    extract_responses_text(response).is_some() || !extract_tool_calls(response, &HashMap::new()).is_empty()
}

fn extract_stream_event_text(event: &Value, saw_delta: bool) -> Option<String> {
    let event_type = event.get("type").and_then(Value::as_str);
    match event_type {
        Some("response.output_text.delta") => nonempty_preserve(event.get("delta").and_then(Value::as_str)),
        Some("response.output_text.done") if !saw_delta => nonempty_preserve(event.get("text").and_then(Value::as_str)),
        Some("response.completed" | "response.done") => event
            .get("response")
            .and_then(|value| serde_json::from_value::<ResponsesResponse>(value.clone()).ok())
            .and_then(|response| extract_responses_text(&response)),
        _ => None,
    }
}

fn extract_stream_output_item(event: &Value) -> Option<ResponsesOutputItem> {
    let event_type = event.get("type").and_then(Value::as_str)?;
    if event_type != "response.output_item.done" {
        return None;
    }
    let item = event.get("item")?.clone();
    serde_json::from_value::<ResponsesOutputItem>(item).ok()
}

fn parse_sse_text(body: &str) -> anyhow::Result<Option<ResponsesResponse>> {
    let mut saw_delta = false;
    let mut delta_accumulator = String::new();
    let mut fallback_text = None;
    let mut output = Vec::new();
    let mut completed_response = None;
    let mut buffer = body.to_string();

    let mut process_event = |event: Value| -> anyhow::Result<()> {
        if let Some(message) = extract_stream_error_message(&event) {
            return Err(anyhow::anyhow!("OpenAI Codex stream error: {message}"));
        }
        if let Some(item) = extract_stream_output_item(&event) {
            output.push(item);
        }
        if matches!(
            event.get("type").and_then(Value::as_str),
            Some("response.completed" | "response.done")
        ) {
            if let Some(response) = event.get("response") {
                if let Ok(parsed) = serde_json::from_value::<ResponsesResponse>(response.clone()) {
                    completed_response = Some(parsed);
                }
            }
        }
        if let Some(text) = extract_stream_event_text(&event, saw_delta) {
            let event_type = event.get("type").and_then(Value::as_str);
            if event_type == Some("response.output_text.delta") {
                saw_delta = true;
                delta_accumulator.push_str(&text);
            } else if fallback_text.is_none() {
                fallback_text = Some(text);
            }
        }
        Ok(())
    };

    let mut process_chunk = |chunk: &str| -> anyhow::Result<()> {
        let data_lines: Vec<String> = chunk
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|line| line.trim().to_string())
            .collect();
        if data_lines.is_empty() {
            return Ok(());
        }

        let joined = data_lines.join("\n");
        let trimmed = joined.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }

        if let Ok(event) = serde_json::from_str::<Value>(trimmed) {
            return process_event(event);
        }

        for line in data_lines {
            let line = line.trim();
            if line.is_empty() || line == "[DONE]" {
                continue;
            }
            if let Ok(event) = serde_json::from_str::<Value>(line) {
                process_event(event)?;
            } else {
                tracing::warn!(
                    "OpenAI Codex provider_response_parse_warning kind=malformed_sse_data_line line={}",
                    super::sanitize_api_error(line)
                );
            }
        }

        Ok(())
    };

    while let Some(idx) = buffer.find("\n\n") {
        let chunk = buffer[..idx].to_string();
        buffer = buffer[idx + 2..].to_string();
        process_chunk(&chunk)?;
    }

    if !buffer.trim().is_empty() {
        process_chunk(&buffer)?;
    }

    if let Some(mut response) = completed_response {
        if response.output.is_empty() && !output.is_empty() {
            response.output = output;
        }
        if response.output_text.is_none() {
            if saw_delta {
                response.output_text = nonempty_preserve(Some(&delta_accumulator));
            } else {
                response.output_text = fallback_text;
            }
        }
        if !has_semantic_output(&response) {
            return Ok(None);
        }
        return Ok(Some(response));
    }

    let output_text = if saw_delta {
        nonempty_preserve(Some(&delta_accumulator))
    } else {
        fallback_text
    };
    if output_text.is_none() && output.is_empty() {
        return Ok(None);
    }

    Ok(Some(ResponsesResponse { output, output_text }))
}

fn extract_stream_error_message(event: &Value) -> Option<String> {
    let event_type = event.get("type").and_then(Value::as_str);

    if event_type == Some("error") {
        return first_nonempty(
            event
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| event.get("code").and_then(Value::as_str))
                .or_else(|| {
                    event
                        .get("error")
                        .and_then(|error| error.get("message"))
                        .and_then(Value::as_str)
                }),
        );
    }

    if event_type == Some("response.failed") {
        return first_nonempty(
            event
                .get("response")
                .and_then(|response| response.get("error"))
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str),
        );
    }

    None
}

fn contains_done_event(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .any(|line| line == "data: [DONE]" || line == "data:[DONE]")
}

fn contains_terminal_response_event(text: &str) -> bool {
    text.split("\n\n").any(|block| {
        let data_lines = block
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("data:"))
            .map(str::trim)
            .collect::<Vec<_>>();
        let data = data_lines.join("\n");
        if data.is_empty() || data == "[DONE]" {
            return false;
        }
        if let Ok(event) = serde_json::from_str::<Value>(&data) {
            return matches!(
                event.get("type").and_then(Value::as_str),
                Some("response.completed" | "response.done" | "response.failed" | "error")
            );
        }
        data_lines.into_iter().any(|line| {
            if line.is_empty() || line == "[DONE]" {
                return false;
            }
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                return false;
            };
            matches!(
                event.get("type").and_then(Value::as_str),
                Some("response.completed" | "response.done" | "response.failed" | "error")
            )
        })
    })
}

fn response_tool_call_chunks(item: ResponsesOutputItem, tool_name_map: &HashMap<String, String>) -> Vec<ToolCallChunk> {
    let response = ResponsesResponse {
        output: vec![item],
        output_text: None,
    };
    extract_tool_calls(&response, tool_name_map)
        .into_iter()
        .enumerate()
        .map(|(index, call)| ToolCallChunk::new(call.id, call.name, call.arguments, index))
        .collect()
}

async fn send_counted_stream_chunk(
    tx: &tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
    mut chunk: StreamChunk,
    count_tokens: bool,
) -> bool {
    if count_tokens {
        chunk = chunk.with_token_estimate();
    }
    tx.send(Ok(chunk)).await.is_ok()
}

fn parse_responses_stream_usage(response: &Value) -> Option<crate::llm::route_decision::TokenUsage> {
    let usage = response.get("usage")?;
    let opt_u32 = |val: Option<&Value>| val.and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
    let prompt_tokens = opt_u32(usage.get("input_tokens").or_else(|| usage.get("prompt_tokens")));
    let completion_tokens = opt_u32(usage.get("output_tokens").or_else(|| usage.get("completion_tokens")));
    let total_tokens = opt_u32(usage.get("total_tokens")).or_else(|| match (prompt_tokens, completion_tokens) {
        (Some(p), Some(c)) => p.checked_add(c),
        _ => None,
    });
    let cache_read_input_tokens = opt_u32(
        usage
            .pointer("/input_tokens_details/cached_tokens")
            .or_else(|| usage.pointer("/prompt_tokens_details/cached_tokens")),
    );
    let reasoning_tokens = opt_u32(
        usage
            .pointer("/output_tokens_details/reasoning_tokens")
            .or_else(|| usage.pointer("/completion_tokens_details/reasoning_tokens")),
    );
    if prompt_tokens.is_none()
        && completion_tokens.is_none()
        && total_tokens.is_none()
        && cache_read_input_tokens.is_none()
        && reasoning_tokens.is_none()
    {
        return None;
    }
    Some(crate::llm::route_decision::TokenUsage {
        prompt_tokens,
        completion_tokens,
        total_tokens,
        cache_creation_input_tokens: None,
        cache_read_input_tokens,
        reasoning_tokens,
        source: crate::llm::route_decision::TokenUsageSource::Reported,
    })
}

async fn process_responses_stream_event(
    event: Value,
    tx: &tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
    saw_delta: &mut bool,
    count_tokens: bool,
    tool_name_map: &HashMap<String, String>,
) -> bool {
    if let Some(message) = extract_stream_error_message(&event) {
        // Prefixed like the buffered path's error, so an upstream message can
        // never read as one of PRX's own (D-069 L-2).
        let _ = tx
            .send(Err(StreamError::Provider(format!(
                "OpenAI Codex stream error: {}",
                super::sanitize_api_error(&message)
            ))))
            .await;
        return true;
    }

    if let Some(item) = extract_stream_output_item(&event) {
        let calls = response_tool_call_chunks(item, tool_name_map);
        if !calls.is_empty() && tx.send(Ok(StreamChunk::tool_call_chunk(calls))).await.is_err() {
            return true;
        }
    }

    match event.get("type").and_then(Value::as_str) {
        Some("response.output_text.delta") => {
            if let Some(text) = nonempty_preserve(event.get("delta").and_then(Value::as_str)) {
                *saw_delta = true;
                if !send_counted_stream_chunk(tx, StreamChunk::delta(text), count_tokens).await {
                    return true;
                }
            }
        }
        Some("response.output_text.done") if !*saw_delta => {
            if let Some(text) = nonempty_preserve(event.get("text").and_then(Value::as_str))
                && !send_counted_stream_chunk(tx, StreamChunk::delta(text), count_tokens).await
            {
                return true;
            }
        }
        Some(kind) if kind.contains("reasoning") && kind.ends_with(".delta") => {
            if let Some(text) = nonempty_preserve(event.get("delta").and_then(Value::as_str))
                && !send_counted_stream_chunk(tx, StreamChunk::reasoning_delta(text), count_tokens).await
            {
                return true;
            }
        }
        Some("response.completed" | "response.done") => {
            if let Some(response_value) = event.get("response") {
                if !*saw_delta
                    && let Ok(response) = serde_json::from_value::<ResponsesResponse>(response_value.clone())
                    && let Some(text) = extract_responses_text(&response)
                    && !send_counted_stream_chunk(tx, StreamChunk::delta(text), count_tokens).await
                {
                    return true;
                }
                if let Some(usage) = parse_responses_stream_usage(response_value)
                    && tx.send(Ok(StreamChunk::usage(usage))).await.is_err()
                {
                    return true;
                }
            }
            let _ = tx.send(Ok(StreamChunk::final_chunk())).await;
            return true;
        }
        _ => {}
    }

    false
}

async fn process_responses_stream_block(
    block: &str,
    tx: &tokio::sync::mpsc::Sender<StreamResult<StreamChunk>>,
    saw_delta: &mut bool,
    count_tokens: bool,
    tool_name_map: &HashMap<String, String>,
) -> bool {
    let data_lines = block
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("data:"))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    if data_lines.is_empty() {
        return false;
    }

    let joined = data_lines.join("\n");
    if joined == "[DONE]" {
        let _ = tx.send(Ok(StreamChunk::final_chunk())).await;
        return true;
    }

    if let Ok(event) = serde_json::from_str::<Value>(&joined) {
        return process_responses_stream_event(event, tx, saw_delta, count_tokens, tool_name_map).await;
    }

    for line in data_lines {
        if line == "[DONE]" {
            let _ = tx.send(Ok(StreamChunk::final_chunk())).await;
            return true;
        }
        match serde_json::from_str::<Value>(line) {
            Ok(event) => {
                if process_responses_stream_event(event, tx, saw_delta, count_tokens, tool_name_map).await {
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

fn responses_stream_to_chunks(
    response: reqwest::Response,
    idle_timeout: Duration,
    count_tokens: bool,
    tool_name_map: HashMap<String, String>,
) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(100);

    super::parameter_capture::spawn(async move {
        let mut bytes_stream = response.bytes_stream();
        let mut buffer = String::new();
        // Byte-level decoder; `buffer` above stays the SSE record accumulator.
        let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
        let mut saw_delta = false;
        let mut sent_final = false;

        while let Some(next) = tokio::time::timeout(idle_timeout, bytes_stream.next())
            .await
            .transpose()
        {
            let item = match next {
                Ok(item) => item,
                Err(_) => {
                    let _ = tx
                        .send(Err(super::liveness::stall_error(STREAM_DECODER_LABEL, idle_timeout)))
                        .await;
                    return;
                }
            };
            let bytes = match item {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = tx.send(Err(StreamError::from(err))).await;
                    return;
                }
            };
            // A character split across chunk boundaries is carried over,
            // not treated as corruption.
            if let Err(err) = decoder.push(&bytes, &mut buffer) {
                let _ = tx.send(Err(err)).await;
                return;
            }

            while let Some(idx) = buffer.find("\n\n") {
                let block = buffer.drain(..idx + 2).collect::<String>();
                sent_final =
                    process_responses_stream_block(&block, &tx, &mut saw_delta, count_tokens, &tool_name_map).await;
                if sent_final {
                    return;
                }
            }
        }

        // A character left half-decoded when the body ended is real truncation.
        if let Err(err) = decoder.finish() {
            let _ = tx.send(Err(err)).await;
            return;
        }

        if !buffer.trim().is_empty() {
            sent_final =
                process_responses_stream_block(&buffer, &tx, &mut saw_delta, count_tokens, &tool_name_map).await;
        }
        if !sent_final {
            let _ = tx.send(Ok(StreamChunk::final_chunk())).await;
        }
    });

    stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|chunk| (chunk, rx)) }).boxed()
}

fn normalize_content_type(value: Option<&str>) -> String {
    first_nonempty(value)
        .map(|raw| raw.to_ascii_lowercase())
        .unwrap_or_else(|| "unknown".to_string())
}

fn decode_responses_payload(body: &str, content_type: Option<&str>) -> anyhow::Result<ResponsesResponse> {
    let normalized_content_type = normalize_content_type(content_type);
    let trimmed = body.trim_start();
    let looks_like_sse = normalized_content_type.contains("text/event-stream")
        || trimmed.starts_with("event:")
        || trimmed.starts_with("data:");
    let looks_like_json =
        normalized_content_type.contains("application/json") || trimmed.starts_with('{') || trimmed.starts_with('[');

    if looks_like_sse {
        if let Some(response) = parse_sse_text(body)? {
            if has_semantic_output(&response) {
                return Ok(response);
            }
        }
    }

    if looks_like_json {
        let parsed: ResponsesResponse = serde_json::from_str(body).map_err(|err| {
            anyhow::anyhow!(
                "OpenAI Codex provider_response_parse_error kind=malformed_json content_type={} detail={}",
                normalized_content_type,
                super::sanitize_api_error(&err.to_string())
            )
        })?;
        if has_semantic_output(&parsed) {
            return Ok(parsed);
        }
    }

    // Keep tolerant fallback order for mislabelled Content-Type.
    if !looks_like_sse {
        if let Some(response) = parse_sse_text(body)? {
            if has_semantic_output(&response) {
                return Ok(response);
            }
        }
    }
    if !looks_like_json {
        if let Ok(parsed) = serde_json::from_str::<ResponsesResponse>(body) {
            if has_semantic_output(&parsed) {
                return Ok(parsed);
            }
        }
    }

    Err(anyhow::anyhow!(
        "OpenAI Codex provider_response_parse_error kind=empty_or_unsupported_payload content_type={} body_len={}",
        normalized_content_type,
        body.len()
    ))
}

async fn decode_responses_body(
    response: reqwest::Response,
    idle_timeout: Duration,
) -> anyhow::Result<ResponsesResponse> {
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string());
    let normalized_content_type = normalize_content_type(content_type.as_deref());
    let is_sse_by_header = normalized_content_type.contains("text/event-stream");

    let mut stream = response.bytes_stream();
    let mut body_bytes = Vec::new();

    loop {
        let next = tokio::time::timeout(idle_timeout, stream.next()).await.map_err(|_| {
            anyhow::anyhow!(
                "OpenAI Codex provider_response_timeout kind=stream_idle_timeout timeout_ms={} content_type={}",
                idle_timeout.as_millis(),
                normalized_content_type
            )
        })?;

        match next {
            Some(Ok(chunk)) => {
                body_bytes.extend_from_slice(&chunk);
                if body_bytes.len() > MAX_CODEX_RESPONSE_BYTES {
                    anyhow::bail!(
                        "OpenAI Codex provider_response_parse_error kind=payload_too_large content_type={} body_len={}",
                        normalized_content_type,
                        body_bytes.len()
                    );
                }

                let current = String::from_utf8_lossy(&body_bytes);
                let looks_sse_by_body =
                    current.contains("\ndata:") || current.starts_with("data:") || current.contains("\nevent:");
                if is_sse_by_header || looks_sse_by_body {
                    if contains_done_event(&current) || contains_terminal_response_event(&current) {
                        break;
                    }
                }
            }
            Some(Err(err)) => {
                anyhow::bail!(
                    "OpenAI Codex provider_response_parse_error kind=body_read_failed content_type={} detail={}",
                    normalized_content_type,
                    super::sanitize_api_error(&err.to_string())
                );
            }
            None => break,
        }
    }

    let body = String::from_utf8_lossy(&body_bytes).into_owned();
    decode_responses_payload(&body, content_type.as_deref())
}

impl OpenAiCodexProvider {
    async fn send_and_decode_full_response(
        &self,
        input: Vec<ResponsesInputItem>,
        instructions: String,
        model: &str,
        tools: Option<Vec<serde_json::Value>>,
    ) -> anyhow::Result<ResponsesResponse> {
        let access_token = self
            .auth
            .get_valid_openai_access_token(self.auth_profile_override.as_deref())
            .await?
            .ok_or_else(|| {
                anyhow::anyhow!("OpenAI Codex auth profile not found. Run `prx auth login --provider openai-codex`.")
            })?;
        let normalized_model = normalize_model_id(model);
        let (text, reasoning) = request_options(normalized_model, self.reasoning_effort_override.clone());

        let request = ResponsesRequest {
            model: normalized_model.to_string(),
            input,
            instructions,
            store: false,
            stream: true,
            text,
            reasoning,
            include: vec!["reasoning.encrypted_content".to_string()],
            tool_choice: "auto".to_string(),
            parallel_tool_calls: true,
            tools,
        };

        let response = self
            .client
            .post(CODEX_RESPONSES_URL)
            .header("Authorization", format!("Bearer {access_token}"))
            .header("accept", "text/event-stream")
            .header("accept-encoding", "identity")
            .header("Content-Type", "application/json")
            .json(&super::parameter_wire::request(
                "openai-codex",
                super::parameter_wire::Format::Responses,
                &request.model,
                &request,
            ))
            .send()
            .await?;

        if !response.status().is_success() {
            return Err(super::api_error("OpenAI Codex", response).await);
        }

        decode_responses_body(response, self.stream_idle_timeout).await
    }

    async fn send_responses_request(
        &self,
        input: Vec<ResponsesInputItem>,
        instructions: String,
        model: &str,
    ) -> anyhow::Result<String> {
        let response = self
            .send_and_decode_full_response(input, instructions, model, None)
            .await?;
        extract_responses_text(&response).ok_or_else(|| anyhow::anyhow!("No response from OpenAI Codex"))
    }

    fn stream_responses_request(
        &self,
        input: Vec<ResponsesInputItem>,
        instructions: String,
        model: &str,
        tools: Option<Vec<serde_json::Value>>,
        tool_name_map: HashMap<String, String>,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let auth = self.auth.clone();
        let auth_profile_override = self.auth_profile_override.clone();
        let client = self.client.clone();
        let idle_timeout = self.stream_idle_timeout;
        let reasoning_effort_override = self.reasoning_effort_override.clone();
        let model = model.to_string();
        let count_tokens = options.count_tokens;

        let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(100);
        super::parameter_capture::spawn(async move {
            let access_token = match auth
                .get_valid_openai_access_token(auth_profile_override.as_deref())
                .await
            {
                Ok(Some(token)) => token,
                Ok(None) => {
                    let _ = tx
                        .send(Err(StreamError::Provider(
                            "OpenAI Codex auth profile not found. Run `prx auth login --provider openai-codex`."
                                .to_string(),
                        )))
                        .await;
                    return;
                }
                Err(err) => {
                    let _ = tx.send(Err(StreamError::Provider(err.to_string()))).await;
                    return;
                }
            };
            let normalized_model = normalize_model_id(&model);
            let (text, reasoning) = request_options(normalized_model, reasoning_effort_override.clone());
            let request = ResponsesRequest {
                model: normalized_model.to_string(),
                input,
                instructions,
                store: false,
                stream: true,
                text,
                reasoning,
                include: vec!["reasoning.encrypted_content".to_string()],
                tool_choice: "auto".to_string(),
                parallel_tool_calls: true,
                tools,
            };

            let response = match super::liveness::CallStart::now()
                .send(
                    STREAM_DECODER_LABEL,
                    client
                        .post(CODEX_RESPONSES_URL)
                        .header("Authorization", format!("Bearer {access_token}"))
                        .header("accept", "text/event-stream")
                        .header("accept-encoding", "identity")
                        .header("Content-Type", "application/json")
                        .json(&super::parameter_wire::request(
                            "openai-codex",
                            super::parameter_wire::Format::Responses,
                            &request.model,
                            &request,
                        )),
                )
                .await
            {
                Ok(response) => response,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };

            if !response.status().is_success() {
                let _ = tx
                    .send(Err(super::stream_api_error("OpenAI Codex", response).await))
                    .await;
                return;
            }

            let mut chunks = responses_stream_to_chunks(response, idle_timeout, count_tokens, tool_name_map);
            while let Some(chunk) = chunks.next().await {
                if tx.send(chunk).await.is_err() {
                    break;
                }
            }
        });

        stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|chunk| (chunk, rx)) }).boxed()
    }
}

#[async_trait]
impl Provider for OpenAiCodexProvider {
    fn capabilities(&self) -> crate::providers::traits::ProviderCapabilities {
        crate::providers::traits::ProviderCapabilities {
            native_tool_calling: true,
            vision: true,
        }
    }

    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        let input = vec![ResponsesInputItem::Message {
            role: "user".to_string(),
            content: vec![ResponsesInputContent {
                kind: "input_text".to_string(),
                text: message.to_string(),
            }],
        }];
        self.send_responses_request(input, resolve_instructions(system_prompt), model)
            .await
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        let (instructions, input) = build_responses_input(messages);
        self.send_responses_request(input, instructions, model).await
    }

    async fn chat(
        &self,
        request: ProviderChatRequest<'_>,
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<ProviderChatResponse> {
        let (instructions, input) = build_responses_input(request.messages);
        let (tools, tool_name_map) = sanitize_codex_tools(convert_tools(self.tool_schema_dialect(), request.tools)?)?;
        let parsed = self
            .send_and_decode_full_response(input, instructions, model, tools)
            .await?;
        Ok(ProviderChatResponse {
            text: extract_responses_text(&parsed),
            tool_calls: extract_tool_calls(&parsed, &tool_name_map),
            reasoning_content: None,
        })
    }

    async fn chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[serde_json::Value],
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<ProviderChatResponse> {
        let (instructions, input) = build_responses_input(messages);
        let native_tools: Option<Vec<serde_json::Value>> = if tools.is_empty() {
            None
        } else {
            Some(
                tools
                    .iter()
                    .cloned()
                    .map(parse_native_tool_spec)
                    .collect::<Result<Vec<_>, _>>()?,
            )
        };
        let (native_tools, tool_name_map) = sanitize_codex_tools(native_tools)?;
        let parsed = self
            .send_and_decode_full_response(input, instructions, model, native_tools)
            .await?;
        Ok(ProviderChatResponse {
            text: extract_responses_text(&parsed),
            tool_calls: extract_tool_calls(&parsed, &tool_name_map),
            reasoning_content: None,
        })
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn stream_chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        _temperature: f64,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let (instructions, input) = build_responses_input(messages);
        let (tools, tool_name_map) =
            match convert_tools(self.tool_schema_dialect(), options.tools.as_deref()).and_then(sanitize_codex_tools) {
                Ok(value) => value,
                Err(err) => return stream::once(async move { Err(StreamError::Provider(err.to_string())) }).boxed(),
            };
        self.stream_responses_request(input, instructions, model, tools, tool_name_map, options)
    }

    fn stream_chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        _temperature: f64,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let input = vec![ResponsesInputItem::Message {
            role: "user".to_string(),
            content: vec![ResponsesInputContent {
                kind: "input_text".to_string(),
                text: message.to_string(),
            }],
        }];
        self.stream_responses_request(
            input,
            resolve_instructions(system_prompt),
            model,
            None,
            HashMap::new(),
            options,
        )
    }
}

// Known rows use the adopted catalog default of medium effort.
fn request_options(model: &str, effort: Option<String>) -> (ResponsesTextOptions, ResponsesReasoningOptions) {
    let legacy = !super::catalog::ReleaseCatalog::embedded_ref().is_ok_and(|catalog| {
        catalog
            .model(&super::ProviderId::of("openai-codex"), normalize_model_id(model))
            .is_some_and(|row| !row.parameters.is_empty())
    });
    (
        ResponsesTextOptions {
            verbosity: legacy.then(|| "medium".into()),
        },
        ResponsesReasoningOptions {
            effort: effort.or_else(|| legacy.then(|| "xhigh".into())),
            summary: "auto".into(),
        },
    )
}

#[allow(clippy::indexing_slicing)]
#[cfg(test)]
mod tests {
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
}
