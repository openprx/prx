//! Wire payloads, history translation, and response normalization for Ollama `/api/chat`.

use crate::llm::route_decision::{ProviderUsageAccumulator, TokenUsage};
use crate::multimodal;
use crate::providers::traits::{ChatMessage, ChatResponse, ToolCall, ToolCallChunk};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

pub(super) const THINKING_ONLY_NOTICE: &str =
    "The model produced only internal reasoning without a final answer. Please try asking again.";

/// Outbound JSON payload posted to `{base_url}/api/chat`.
#[derive(Debug, Serialize)]
pub(super) struct WireChatPayload {
    pub(super) model: String,
    pub(super) messages: Vec<WireTurnMessage>,
    pub(super) stream: bool,
    pub(super) options: WireRuntimeOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) think: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Vec<Value>>,
}

/// Generation knobs nested under `options` in Ollama's chat payload.
#[derive(Debug, Serialize)]
pub(super) struct WireRuntimeOptions {
    pub(super) temperature: f64,
    pub(super) num_ctx: usize,
}

/// Single conversation entry encoded for Ollama's `/api/chat` history array.
#[derive(Debug, Serialize)]
pub(super) struct WireTurnMessage {
    pub(super) role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) images: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_calls: Option<Vec<WireAssistantCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_name: Option<String>,
}

impl WireTurnMessage {
    pub(super) fn plain(role: impl Into<String>, text: Option<String>) -> Self {
        Self {
            role: role.into(),
            content: text,
            images: None,
            tool_calls: None,
            tool_name: None,
        }
    }

    pub(super) fn user_with_media(text: Option<String>, media: Option<Vec<String>>) -> Self {
        Self {
            role: "user".to_owned(),
            content: text,
            images: media,
            tool_calls: None,
            tool_name: None,
        }
    }
}

/// Outbound assistant tool invocation in Ollama's history format.
#[derive(Debug, Serialize)]
pub(super) struct WireAssistantCall {
    #[serde(rename = "type")]
    pub(super) call_kind: String,
    pub(super) function: WireFunctionSpec,
}

/// Function name and decoded JSON argument map sent back in assistant history.
#[derive(Debug, Serialize)]
pub(super) struct WireFunctionSpec {
    pub(super) name: String,
    pub(super) arguments: Value,
}

/// Non-streaming JSON body returned by Ollama `/api/chat`.
#[derive(Debug, Deserialize)]
pub(super) struct SyncChatReply {
    pub(super) message: InboundReplyMessage,
    #[serde(default)]
    pub(super) prompt_eval_count: Option<Value>,
    #[serde(default)]
    pub(super) eval_count: Option<Value>,
}

/// Single NDJSON frame emitted by Ollama `/api/chat` when `stream` is enabled.
#[derive(Debug, Deserialize)]
pub(super) struct NdjsonStreamFrame {
    #[serde(default)]
    pub(super) message: Option<InboundReplyMessage>,
    #[serde(default)]
    pub(super) done: bool,
    #[serde(default)]
    pub(super) prompt_eval_count: Option<Value>,
    #[serde(default)]
    pub(super) eval_count: Option<Value>,
}

/// Assistant message block carried inside synchronous and streaming replies.
#[derive(Debug, Deserialize)]
pub(super) struct InboundReplyMessage {
    #[serde(default)]
    pub(super) content: String,
    #[serde(default)]
    pub(super) tool_calls: Vec<InboundToolInvocation>,
    #[serde(default)]
    pub(super) thinking: Option<String>,
}

/// Tool call record emitted by an Ollama model.
#[derive(Debug, Deserialize)]
pub(super) struct InboundToolInvocation {
    pub(super) id: Option<String>,
    pub(super) function: InboundFunctionTarget,
}

/// Function target inside an [`InboundToolInvocation`].
#[derive(Debug, Deserialize)]
pub(super) struct InboundFunctionTarget {
    pub(super) name: String,
    #[serde(default)]
    pub(super) arguments: Value,
}

/// Split `[IMAGE:...]` markers from user prompt text into base64 payloads for Ollama.
pub(super) fn split_user_media(raw_text: &str) -> (Option<String>, Option<Vec<String>>) {
    let (without_markers, markers) = multimodal::parse_image_markers(raw_text);
    if markers.is_empty() {
        return (Some(raw_text.to_owned()), None);
    }

    let encoded_images: Vec<String> = markers
        .iter()
        .filter_map(|marker| multimodal::extract_ollama_image_payload(marker))
        .collect();
    if encoded_images.is_empty() {
        return (Some(raw_text.to_owned()), None);
    }

    let trimmed = without_markers.trim();
    let text_part = (!trimmed.is_empty()).then(|| trimmed.to_owned());
    (text_part, Some(encoded_images))
}

fn decode_json_arguments(encoded: &str) -> Value {
    serde_json::from_str(encoded).unwrap_or_else(|_| serde_json::json!({}))
}

/// Translate internal PRX [`ChatMessage`] history into Ollama's native message list.
///
/// Assistant turns carrying serialized `tool_calls` and subsequent `tool` result turns
/// are unpacked so Ollama receives structured `tool_calls` objects and correlated
/// `tool_name` fields.
pub(super) fn encode_history(history: &[ChatMessage]) -> Vec<WireTurnMessage> {
    let mut call_names: HashMap<String, String> = HashMap::new();
    let mut out = Vec::with_capacity(history.len());

    for entry in history {
        match entry.role.as_str() {
            "assistant" => {
                if let Some(structured) = try_unpack_assistant_calls(&entry.content, &mut call_names) {
                    out.push(structured);
                    continue;
                }
                out.push(WireTurnMessage::plain("assistant", Some(entry.content.clone())));
            }
            "tool" => {
                if let Some(tool_turn) = try_unpack_tool_result(&entry.content, &call_names) {
                    out.push(tool_turn);
                    continue;
                }
                out.push(WireTurnMessage::plain("tool", Some(entry.content.clone())));
            }
            "user" => {
                let (text, media) = split_user_media(&entry.content);
                out.push(WireTurnMessage::user_with_media(text, media));
            }
            other_role => {
                out.push(WireTurnMessage::plain(other_role, Some(entry.content.clone())));
            }
        }
    }

    out
}

fn try_unpack_assistant_calls(raw_body: &str, call_names: &mut HashMap<String, String>) -> Option<WireTurnMessage> {
    let envelope: Value = serde_json::from_str(raw_body).ok()?;
    let calls_val = envelope.get("tool_calls")?.clone();
    let decoded_calls: Vec<ToolCall> = serde_json::from_value(calls_val).ok()?;

    let wire_calls: Vec<WireAssistantCall> = decoded_calls
        .into_iter()
        .map(|item| {
            call_names.insert(item.id, item.name.clone());
            WireAssistantCall {
                call_kind: "function".to_owned(),
                function: WireFunctionSpec {
                    name: item.name,
                    arguments: decode_json_arguments(&item.arguments),
                },
            }
        })
        .collect();

    let text = envelope.get("content").and_then(Value::as_str).map(ToOwned::to_owned);

    Some(WireTurnMessage {
        role: "assistant".to_owned(),
        content: text,
        images: None,
        tool_calls: Some(wire_calls),
        tool_name: None,
    })
}

fn try_unpack_tool_result(raw_body: &str, call_names: &HashMap<String, String>) -> Option<WireTurnMessage> {
    let envelope: Value = serde_json::from_str(raw_body).ok()?;
    if !envelope.is_object() {
        return None;
    }

    let resolved_name = envelope
        .get("tool_name")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            envelope
                .get("tool_call_id")
                .and_then(Value::as_str)
                .and_then(|call_id| call_names.get(call_id))
                .cloned()
        });

    let result_text = envelope
        .get("content")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| (!raw_body.trim().is_empty()).then(|| raw_body.to_owned()));

    Some(WireTurnMessage {
        role: "tool".to_owned(),
        content: result_text,
        images: None,
        tool_calls: None,
        tool_name: resolved_name,
    })
}

/// Normalize quirky local-model tool names and nested wrapper payloads into
/// `(canonical_tool_name, arguments_object)`.
pub(super) fn unwrap_invocation_target(invocation: &InboundToolInvocation) -> (String, Value) {
    let raw_name = invocation.function.name.as_str();
    let raw_args = &invocation.function.arguments;

    let is_wrapper = raw_name == "tool_call"
        || raw_name == "tool.call"
        || raw_name.starts_with("tool_call>")
        || raw_name.starts_with("tool_call<");

    if is_wrapper && let Some(inner_name) = raw_args.get("name").and_then(Value::as_str) {
        let inner_args = raw_args
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        tracing::debug!(
            outer = raw_name,
            inner = inner_name,
            "unwrapped nested Ollama tool invocation envelope"
        );
        return (inner_name.to_owned(), inner_args);
    }

    if let Some(unprefixed) = raw_name.strip_prefix("tool.") {
        return (unprefixed.to_owned(), raw_args.clone());
    }

    (raw_name.to_owned(), raw_args.clone())
}

/// Encode native Ollama tool calls into the JSON envelope expected by non-structured
/// string-based loop callers (`chat_with_system` / `chat_with_history`).
pub(super) fn serialize_calls_for_text_loop(invocations: &[InboundToolInvocation]) -> String {
    let items: Vec<Value> = invocations
        .iter()
        .map(|entry| {
            let (name, args_obj) = unwrap_invocation_target(entry);
            let encoded_args = serde_json::to_string(&args_obj).unwrap_or_else(|_| "{}".to_owned());
            serde_json::json!({
                "id": entry.id,
                "type": "function",
                "function": {
                    "name": name,
                    "arguments": encoded_args,
                }
            })
        })
        .collect();

    serde_json::json!({
        "content": "",
        "tool_calls": items,
    })
    .to_string()
}

/// Convert streaming Ollama tool invocations into [`ToolCallChunk`] items.
pub(super) fn into_stream_tool_chunks(invocations: Vec<InboundToolInvocation>) -> Vec<ToolCallChunk> {
    invocations
        .iter()
        .enumerate()
        .map(|(slot, entry)| {
            let (name, args_obj) = unwrap_invocation_target(entry);
            let call_id = entry.id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let args_json = serde_json::to_string(&args_obj).unwrap_or_else(|_| "{}".to_owned());
            ToolCallChunk::new(call_id, name, args_json, slot)
        })
        .collect()
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    input.chars().take(max_chars).collect()
}

/// Map a synchronous Ollama reply message into PRX's structured [`ChatResponse`],
/// keeping `thinking` isolated in `reasoning_content`.
pub(super) fn into_structured_chat_response(msg: InboundReplyMessage) -> ChatResponse {
    let reasoning = msg
        .thinking
        .as_ref()
        .filter(|thought| !thought.trim().is_empty())
        .cloned();

    if !msg.tool_calls.is_empty() {
        let calls: Vec<ToolCall> = msg
            .tool_calls
            .iter()
            .map(|entry| {
                let (name, args_obj) = unwrap_invocation_target(entry);
                ToolCall {
                    id: entry.id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                    name,
                    arguments: serde_json::to_string(&args_obj).unwrap_or_else(|_| "{}".to_owned()),
                }
            })
            .collect();
        let visible_text = (!msg.content.is_empty()).then_some(msg.content);
        return ChatResponse {
            text: visible_text,
            tool_calls: calls,
            reasoning_content: reasoning,
        };
    }

    if msg.content.is_empty() {
        if let Some(thought) = &msg.thinking {
            let preview = truncate_chars(thought, 100);
            tracing::warn!(
                preview = %preview,
                "Ollama reply carried internal thinking without visible output"
            );
            return ChatResponse {
                text: Some(THINKING_ONLY_NOTICE.to_owned()),
                tool_calls: Vec::new(),
                reasoning_content: reasoning,
            };
        }
        tracing::warn!("Ollama reply carried neither visible text nor tool invocations");
    }

    ChatResponse {
        text: Some(msg.content),
        tool_calls: Vec::new(),
        reasoning_content: reasoning,
    }
}

/// Map a synchronous Ollama reply message into a flat string for legacy one-shot/history methods.
pub(super) fn into_flat_reply_text(msg: InboundReplyMessage) -> String {
    if !msg.tool_calls.is_empty() {
        tracing::debug!(
            count = msg.tool_calls.len(),
            "formatting native Ollama tool calls for text loop"
        );
        return serialize_calls_for_text_loop(&msg.tool_calls);
    }

    if msg.content.is_empty() {
        if let Some(thought) = &msg.thinking {
            let log_preview = truncate_chars(thought, 100);
            tracing::warn!(
                preview = %log_preview,
                "Ollama reply stopped after thinking block without visible output"
            );
            let reply_preview = truncate_chars(thought, 200);
            return format!(
                "I was thinking about this: {reply_preview}... but I didn't complete my response. Could you try asking again?"
            );
        }
        tracing::warn!("Ollama reply carried empty content and zero tool calls");
    }

    msg.content
}

/// Convert Ollama's `prompt_eval_count` and `eval_count` fields into reported [`TokenUsage`].
///
/// Returns `None` when either counter is absent, non-integer, or out of `u32` bounds.
pub(super) fn reported_usage_from_counts(
    prompt_count: Option<&Value>,
    completion_count: Option<&Value>,
) -> Option<TokenUsage> {
    let prompt_tokens = prompt_count
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())?;
    let completion_tokens = completion_count
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())?;
    Some(TokenUsage::reported(
        Some(prompt_tokens),
        Some(completion_tokens),
        Some(prompt_tokens.saturating_add(completion_tokens)),
    ))
}

/// Fallback character-based token usage estimator when Ollama omits eval counts.
pub(super) fn estimate_response_tokens(reply: &ChatResponse) -> TokenUsage {
    let visible_chars = reply.text.as_deref().map_or(0, |s| s.chars().count());
    let reasoning_chars = reply.reasoning_content.as_deref().map_or(0, |s| s.chars().count());
    ProviderUsageAccumulator::new().finish_or_estimate_completion_chars(visible_chars + reasoning_chars)
}
