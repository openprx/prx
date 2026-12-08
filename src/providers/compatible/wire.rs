//! Request and response wire types of the OpenAI-compatible provider.

use super::usage::OpenAiCompatibleUsage;
use crate::llm::route_decision::TokenUsage;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
pub(super) struct ApiChatRequest {
    pub(super) model: String,
    pub(super) messages: Vec<Message>,
    pub(super) temperature: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Vec<serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_choice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stream_options: Option<StreamUsageOptions>,
}

#[derive(Debug, Serialize)]
pub(super) struct Message {
    pub(super) role: String,
    pub(super) content: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct ApiChatResponse {
    #[serde(default)]
    pub(super) id: Option<String>,
    pub(super) choices: Vec<Choice>,
    #[serde(default)]
    pub(super) usage: Option<OpenAiCompatibleUsage>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Choice {
    pub(super) message: ResponseMessage,
}

/// Remove `<think>...</think>` blocks from model output.
/// Some reasoning models (e.g. MiniMax) embed their chain-of-thought inline
/// in the `content` field rather than a separate `reasoning_content` field.
/// The resulting `<think>` tags must be stripped before returning to the user.
pub(super) fn strip_think_tags(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        if let Some(start) = rest.find("<think>") {
            result.push_str(&rest[..start]);
            if let Some(end) = rest[start..].find("</think>") {
                rest = &rest[start + end + "</think>".len()..];
            } else {
                // Unclosed tag: drop the rest to avoid leaking partial reasoning.
                break;
            }
        } else {
            result.push_str(rest);
            break;
        }
    }
    result.trim().to_string()
}

/// Extract the concatenated text inside `<think>...</think>` blocks. Inverse of
/// [`strip_think_tags`]: returns `None` when no closed `<think>` block exists.
/// Used to route inline reasoning (MiniMax-style) to the `reasoning_content`
/// field instead of silently dropping it.
pub(super) fn extract_think_tags(s: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find("<think>") {
        let after_open = &rest[start + "<think>".len()..];
        if let Some(end) = after_open.find("</think>") {
            parts.push(&after_open[..end]);
            rest = &after_open[end + "</think>".len()..];
        } else {
            // Unclosed tag — drop trailing partial reasoning.
            break;
        }
    }
    if parts.is_empty() {
        None
    } else {
        let joined = parts
            .iter()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if joined.is_empty() { None } else { Some(joined) }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct ResponseMessage {
    #[serde(default)]
    pub(super) content: Option<String>,
    /// Reasoning/thinking models (e.g. Qwen3, GLM-4) may return their output
    /// in `reasoning_content` instead of `content`. Used as automatic fallback.
    #[serde(default)]
    pub(super) reasoning_content: Option<String>,
    #[serde(default)]
    pub(super) tool_calls: Option<Vec<ToolCall>>,
}

impl ResponseMessage {
    /// Visible text content only. `<think>...</think>` inline blocks (MiniMax
    /// and similar) are stripped — they are not user-facing output. The
    /// dedicated `reasoning_content` field is NOT merged in; it is exposed
    /// separately via [`Self::reasoning`].
    pub(super) fn visible_content(&self) -> String {
        self.content
            .as_ref()
            .filter(|c| !c.is_empty())
            .map(|content| strip_think_tags(content))
            .filter(|c| !c.is_empty())
            .unwrap_or_default()
    }

    /// Visible content as Option (`None` when truly empty). Same semantics as
    /// [`Self::visible_content`] — reasoning is not merged in.
    pub(super) fn visible_content_optional(&self) -> Option<String> {
        self.content
            .as_ref()
            .filter(|c| !c.is_empty())
            .map(|content| strip_think_tags(content))
            .filter(|c| !c.is_empty())
    }

    /// Reasoning/thinking content.
    ///
    /// Combines:
    ///   1. Dedicated `reasoning_content` field (Qwen3, GLM-4 family).
    ///   2. `<think>...</think>` blocks lifted from inline `content` (MiniMax).
    ///
    /// Returns `None` when neither source yields non-empty reasoning.
    pub(super) fn reasoning(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(inline) = self.content.as_ref().and_then(|c| extract_think_tags(c)) {
            let trimmed = inline.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
        if let Some(rc) = self.reasoning_content.as_ref() {
            let trimmed = rc.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
        if parts.is_empty() { None } else { Some(parts.join("\n")) }
    }

    /// Legacy fallback for paths that must return a single string and cannot
    /// surface reasoning separately (`chat_with_system`,
    /// `chat_with_history`). Prefers visible content; logs and drops reasoning
    /// if only reasoning is available.
    pub(super) fn fallback_text_for_legacy_api(&self) -> String {
        let visible = self.visible_content();
        if !visible.is_empty() {
            return visible;
        }
        if let Some(r) = self.reasoning() {
            tracing::warn!(
                reasoning_chars = r.chars().count(),
                "Provider returned only reasoning_content; legacy String-returning API drops reasoning"
            );
        }
        String::new()
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct ToolCall {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) id: Option<String>,
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    pub(super) function: Option<Function>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Function {
    pub(super) name: Option<String>,
    pub(super) arguments: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct NativeChatRequest {
    pub(super) model: String,
    pub(super) messages: Vec<NativeMessage>,
    pub(super) temperature: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Vec<serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_choice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stream_options: Option<StreamUsageOptions>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(super) struct StreamUsageOptions {
    pub(super) include_usage: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct NativeMessage {
    pub(super) role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) content: Option<NativeMessageContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reasoning_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(super) enum NativeMessageContent {
    Text(String),
    Parts(Vec<NativeContentPart>),
}

#[derive(Debug, Serialize)]
#[serde(tag = "type")]
pub(super) enum NativeContentPart {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image_url")]
    ImageUrl { image_url: NativeImageUrl },
}

#[derive(Debug, Serialize)]
pub(super) struct NativeImageUrl {
    pub(super) url: String,
}

#[derive(Debug, Serialize)]
pub(super) struct ResponsesRequest {
    pub(super) model: String,
    pub(super) input: Vec<ResponsesInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) instructions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stream: Option<bool>,
}

#[derive(Debug, Serialize)]
pub(super) struct ResponsesInput {
    pub(super) role: String,
    pub(super) content: ResponsesInputContent,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub(super) enum ResponsesInputContent {
    Text(String),
    Parts(Vec<ResponsesInputPart>),
}

impl PartialEq<&str> for ResponsesInputContent {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, Self::Text(text) if text == *other)
    }
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "type")]
pub(super) enum ResponsesInputPart {
    #[serde(rename = "input_text")]
    InputText { text: String },
    #[serde(rename = "input_image")]
    InputImage { image_url: String },
}

#[derive(Debug, Deserialize)]
pub(super) struct ResponsesResponse {
    #[serde(default)]
    pub(super) output: Vec<ResponsesOutput>,
    #[serde(default)]
    pub(super) output_text: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ResponsesOutput {
    #[serde(default)]
    pub(super) content: Vec<ResponsesContent>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ResponsesContent {
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    pub(super) text: Option<String>,
}

// ---------------------------------------------------------------
// Streaming support (SSE parser)
// ---------------------------------------------------------------

/// Server-Sent Event stream chunk for OpenAI-compatible streaming.
#[derive(Debug, Deserialize)]
pub(super) struct StreamChunkResponse {
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) choices: Vec<StreamChoice>,
    #[serde(default)]
    pub(super) usage: Option<OpenAiCompatibleUsage>,
    /// A failure reported inside a stream that already answered 200.
    #[serde(default)]
    pub(super) error: Option<StreamErrorObject>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct StreamErrorObject {
    #[serde(default)]
    pub(super) message: Option<String>,
    #[serde(default, rename = "type")]
    pub(super) kind: Option<String>,
    #[serde(default)]
    pub(super) code: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct StreamChoice {
    #[serde(default)]
    pub(super) delta: StreamDelta,
    #[serde(default)]
    pub(super) finish_reason: Option<String>,
}

/// Per-choice delta. Mirrors the OpenAI Chat Completions streaming format used
/// by Groq, Mistral, Cohere (via `/compatibility` endpoint), MiniMax, GLM, etc.
#[derive(Debug, Default, Deserialize)]
pub(super) struct StreamDelta {
    /// Visible content token fragment.
    #[serde(default)]
    pub(super) content: Option<String>,
    /// Reasoning/thinking models may stream output via `reasoning_content`.
    #[serde(default)]
    pub(super) reasoning_content: Option<String>,
    /// **S3 T3-2-D**: incremental tool-call deltas. Each entry is keyed by
    /// `index` and may carry an `id`, a `function.name`, and/or a
    /// `function.arguments` fragment to be concatenated with prior fragments
    /// for the same index.
    #[serde(default)]
    pub(super) tool_calls: Option<Vec<StreamSseToolCall>>,
}

/// A single tool-call delta within `choices[].delta.tool_calls[]`.
///
/// OpenAI-compatible providers stream the leading delta with `id` + `type` +
/// `function.name` and then a sequence of deltas carrying only
/// `function.arguments` fragments keyed by the same `index`.
#[derive(Debug, Deserialize)]
pub(super) struct StreamSseToolCall {
    /// Concurrent-call slot (0..N).
    #[serde(default)]
    pub(super) index: usize,
    /// Provider-assigned call id. Usually present only on the first delta.
    #[serde(default)]
    pub(super) id: Option<String>,
    /// Function payload (`name` + incremental `arguments`).
    #[serde(default)]
    pub(super) function: Option<StreamSseFunction>,
}

/// Function payload inside a streaming tool-call delta.
#[derive(Debug, Deserialize)]
pub(super) struct StreamSseFunction {
    /// Tool name (only present on the leading delta).
    #[serde(default)]
    pub(super) name: Option<String>,
    /// Incremental fragment of the JSON arguments string.
    #[serde(default)]
    pub(super) arguments: Option<String>,
}

/// Outcome of parsing a single SSE line from an OpenAI-compatible provider.
#[derive(Debug, Default)]
pub(super) struct SseEvent {
    /// Visible content delta (`choices[].delta.content`).
    pub(super) content: Option<String>,
    /// Reasoning/thinking delta (`choices[].delta.reasoning_content`).
    /// Streamed separately so the consumer can route it independently.
    pub(super) reasoning: Option<String>,
    /// Incremental tool-call deltas (`choices[].delta.tool_calls[]`).
    /// Empty for ordinary content/reasoning chunks.
    pub(super) tool_call_deltas: Vec<StreamSseToolCall>,
    /// `choices[].finish_reason`; `Some("tool_calls")` is the signal to flush
    /// the accumulated tool-call buffer.
    pub(super) finish_reason: Option<String>,
    /// Provider-reported usage, usually delivered on a final usage-only chunk.
    pub(super) usage: Option<TokenUsage>,
    /// Sanitized upstream provider response ID (`id` field of the SSE payload).
    pub(super) response_id: Option<String>,
    /// `true` when the chunk was the `[DONE]` sentinel.
    pub(super) done_sentinel: bool,
}

impl SseEvent {
    /// `true` when the event carries no payload at all (no content, no
    /// reasoning, no tool deltas, no finish reason and not the DONE sentinel).
    pub(super) const fn is_noop(&self) -> bool {
        self.content.is_none()
            && self.reasoning.is_none()
            && self.tool_call_deltas.is_empty()
            && self.finish_reason.is_none()
            && self.usage.is_none()
            && self.response_id.is_none()
            && !self.done_sentinel
    }
}
