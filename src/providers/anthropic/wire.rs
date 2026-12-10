//! Anthropic Messages API wire structures, prompt-cache breakpoints, and base64 image blocks.

use crate::llm::route_decision::TokenUsage;
use crate::multimodal;
use crate::providers::cache_breakpoints::{self, CacheControl};
use crate::providers::traits::{ChatMessage, ChatResponse as ProviderChatResponse, ToolCall as ProviderToolCall};
use crate::tools::{ToolSchemaDialect, ToolSpec};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

pub(super) const ANTHROPIC_DEFAULT_MAX_TOKENS: u32 = 4096;
const IMAGE_BASE64_WARN_LIMIT_BYTES: usize = 20 * 1024 * 1024;

#[derive(Debug, Serialize)]
pub(super) struct ChatRequest {
    pub(super) model: String,
    pub(super) max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) system: Option<String>,
    pub(super) messages: Vec<Message>,
    pub(super) temperature: f64,
}

#[derive(Debug, Serialize)]
pub(super) struct Message {
    pub(super) role: String,
    pub(super) content: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct ChatResponse {
    pub(super) content: Vec<ContentBlock>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ContentBlock {
    #[serde(rename = "type")]
    pub(super) kind: String,
    #[serde(default)]
    pub(super) text: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct NativeChatRequest<'a> {
    pub(super) model: String,
    pub(super) max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) system: Option<SystemPrompt>,
    pub(super) messages: Vec<NativeMessage>,
    pub(super) temperature: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Vec<NativeToolSpec<'a>>>,
}

#[derive(Debug, Serialize)]
pub(super) struct OwnedNativeToolSpec {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) input_schema: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cache_control: Option<CacheControl>,
}

impl From<NativeToolSpec<'_>> for OwnedNativeToolSpec {
    fn from(borrowed: NativeToolSpec<'_>) -> Self {
        Self {
            name: borrowed.name.to_owned(),
            description: borrowed.description.to_owned(),
            input_schema: borrowed.input_schema,
            cache_control: borrowed.cache_control,
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct StreamingChatRequest {
    pub(super) model: String,
    pub(super) max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) system: Option<SystemPrompt>,
    pub(super) messages: Vec<NativeMessage>,
    pub(super) temperature: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Vec<OwnedNativeToolSpec>>,
    pub(super) stream: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct NativeMessage {
    pub(super) role: String,
    pub(super) content: Vec<NativeContentOut>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type")]
pub(super) enum NativeContentOut {
    #[serde(rename = "text")]
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    #[serde(rename = "image")]
    Image { source: NativeImageSource },
}

#[derive(Debug, Serialize)]
pub(super) struct NativeImageSource {
    #[serde(rename = "type")]
    pub(super) source_type: String,
    pub(super) media_type: String,
    pub(super) data: String,
}

#[derive(Debug, Serialize)]
pub(super) struct NativeToolSpec<'a> {
    pub(super) name: &'a str,
    pub(super) description: &'a str,
    pub(super) input_schema: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cache_control: Option<CacheControl>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(super) enum SystemPrompt {
    String(String),
    Blocks(Vec<SystemBlock>),
}

#[derive(Debug, Serialize)]
pub(super) struct SystemBlock {
    #[serde(rename = "type")]
    pub(super) block_type: String,
    pub(super) text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cache_control: Option<CacheControl>,
}

#[derive(Debug, Deserialize)]
pub(super) struct NativeChatResponse {
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) content: Vec<NativeContentIn>,
    #[serde(default)]
    pub(super) usage: Option<AnthropicUsage>,
}

#[derive(Debug, Deserialize)]
pub(super) struct NativeContentIn {
    #[serde(rename = "type")]
    pub(super) kind: String,
    #[serde(default)]
    pub(super) text: Option<String>,
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) input: Option<serde_json::Value>,
    #[serde(default)]
    pub(super) thinking: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
pub(super) struct AnthropicUsage {
    #[serde(default)]
    pub(super) input_tokens: Option<u32>,
    #[serde(default)]
    pub(super) output_tokens: Option<u32>,
    #[serde(default)]
    pub(super) cache_creation_input_tokens: Option<u32>,
    #[serde(default)]
    pub(super) cache_read_input_tokens: Option<u32>,
}

const fn add_present_u32(first: Option<u32>, second: Option<u32>, third: Option<u32>) -> Option<u32> {
    if first.is_none() && second.is_none() && third.is_none() {
        return None;
    }
    let mut sum = 0u32;
    if let Some(v) = first {
        sum = sum.saturating_add(v);
    }
    if let Some(v) = second {
        sum = sum.saturating_add(v);
    }
    if let Some(v) = third {
        sum = sum.saturating_add(v);
    }
    Some(sum)
}

impl AnthropicUsage {
    pub(super) const fn into_reported(self) -> TokenUsage {
        let full_prompt = add_present_u32(
            self.input_tokens,
            self.cache_creation_input_tokens,
            self.cache_read_input_tokens,
        );
        let full_total = match (full_prompt, self.output_tokens) {
            (Some(inp), Some(out)) => Some(inp.saturating_add(out)),
            _ => None,
        };
        TokenUsage::reported_with_cache(
            full_prompt,
            self.output_tokens,
            full_total,
            self.cache_creation_input_tokens,
            self.cache_read_input_tokens,
        )
    }

    pub(super) const fn has_any_tokens(self) -> bool {
        self.input_tokens.is_some()
            || self.output_tokens.is_some()
            || self.cache_creation_input_tokens.is_some()
            || self.cache_read_input_tokens.is_some()
    }

    pub(super) const fn merge_from(&mut self, newer: Self) {
        if newer.input_tokens.is_some() {
            self.input_tokens = newer.input_tokens;
        }
        if newer.output_tokens.is_some() {
            self.output_tokens = newer.output_tokens;
        }
        if newer.cache_creation_input_tokens.is_some() {
            self.cache_creation_input_tokens = newer.cache_creation_input_tokens;
        }
        if newer.cache_read_input_tokens.is_some() {
            self.cache_read_input_tokens = newer.cache_read_input_tokens;
        }
    }
}

/// Stamp `cache_control: {"type": "ephemeral"}` onto the trailing block of `msg`
/// when that block supports cache markers (`Text`, `ToolUse`, `ToolResult`).
pub(super) fn mark_last_block(msg: &mut NativeMessage) {
    if let Some(
        NativeContentOut::Text { cache_control, .. }
        | NativeContentOut::ToolUse { cache_control, .. }
        | NativeContentOut::ToolResult { cache_control, .. },
    ) = msg.content.last_mut()
    {
        *cache_control = Some(CacheControl::ephemeral());
    }
}

pub(super) fn stamp_conversation_breakpoints(history: &[ChatMessage], wire_messages: &mut [NativeMessage]) {
    let non_sys_count = history.iter().filter(|m| m.role != "system").count();
    if !cache_breakpoints::should_cache_conversation(non_sys_count) {
        return;
    }
    let non_sys_roles: Vec<&str> = history
        .iter()
        .filter(|m| m.role != "system")
        .map(|m| m.role.as_str())
        .collect();
    for slot_idx in cache_breakpoints::conversation_breakpoint_indices(&non_sys_roles) {
        if let Some(target_msg) = wire_messages.get_mut(slot_idx) {
            mark_last_block(target_msg);
        }
    }
}

pub(super) fn decode_base64_image_uri(uri: &str) -> Option<NativeImageSource> {
    let body = uri.strip_prefix("data:")?;
    let (header_part, encoded_payload) = body.split_once(',')?;
    let raw_mime = header_part.strip_suffix(";base64")?;
    let compact_b64: String = encoded_payload.chars().filter(|ch| !ch.is_whitespace()).collect();
    if raw_mime.is_empty() || compact_b64.is_empty() {
        return None;
    }

    let media_type = raw_mime.trim().to_ascii_lowercase();
    match STANDARD.decode(&compact_b64) {
        Ok(raw_bytes) => {
            if raw_bytes.len() > IMAGE_BASE64_WARN_LIMIT_BYTES {
                tracing::warn!(
                    media_type = media_type,
                    size_bytes = raw_bytes.len(),
                    limit_bytes = IMAGE_BASE64_WARN_LIMIT_BYTES,
                    "Anthropic base64 image payload exceeds recommended size threshold"
                );
            }
        }
        Err(_) => {
            tracing::warn!(
                media_type = media_type,
                "Anthropic base64 image payload failed validation decode"
            );
        }
    }

    Some(NativeImageSource {
        source_type: "base64".to_string(),
        media_type,
        data: compact_b64,
    })
}

fn push_nonempty_text_block(out: &mut Vec<NativeContentOut>, segment: &str) {
    if !segment.is_empty() {
        out.push(NativeContentOut::Text {
            text: segment.to_string(),
            cache_control: None,
        });
    }
}

pub(super) fn split_user_content_blocks(raw: &str) -> Vec<NativeContentOut> {
    let (_, extracted_refs) = multimodal::parse_image_markers(raw);
    if extracted_refs.is_empty() {
        return vec![NativeContentOut::Text {
            text: raw.to_string(),
            cache_control: None,
        }];
    }

    let mut blocks = Vec::new();
    let mut tail = raw;

    while let Some(open_pos) = tail.find("[IMAGE:") {
        let marker_body_start = open_pos + "[IMAGE:".len();
        let Some(after_open) = tail.get(marker_body_start..) else {
            break;
        };
        let Some(close_rel) = after_open.find(']') else {
            break;
        };

        let candidate_uri = after_open.get(..close_rel).unwrap_or_default().trim();
        let after_marker = marker_body_start + close_rel + 1;

        if let Some(img_source) = decode_base64_image_uri(candidate_uri) {
            if let Some(leading) = tail.get(..open_pos) {
                push_nonempty_text_block(&mut blocks, leading);
            }
            blocks.push(NativeContentOut::Image { source: img_source });
        } else if let Some(verbatim) = tail.get(..after_marker) {
            push_nonempty_text_block(&mut blocks, verbatim);
        }

        tail = tail.get(after_marker..).unwrap_or_default();
    }

    push_nonempty_text_block(&mut blocks, tail);

    if blocks.is_empty() {
        vec![NativeContentOut::Text {
            text: raw.to_string(),
            cache_control: None,
        }]
    } else {
        blocks
    }
}

pub(super) fn lower_anthropic_tools<'a>(
    dialect: ToolSchemaDialect,
    tools: Option<&'a [ToolSpec]>,
) -> anyhow::Result<Option<Vec<NativeToolSpec<'a>>>> {
    let Some(specs) = tools.filter(|slice| !slice.is_empty()) else {
        return Ok(None);
    };
    let mut lowered_specs = Vec::with_capacity(specs.len());

    for spec in specs {
        let first_pass = dialect.wire_schema(&spec.name, &spec.parameters).map_err(|err| {
            crate::providers::ProviderCapabilityError {
                provider: "anthropic".to_string(),
                capability: "tool_schema_dialect".to_string(),
                message: err.to_string(),
            }
        })?;
        let inlined = crate::tools::schema::SchemaCleanr::clean_for_anthropic(first_pass.into_owned());
        let final_schema = match dialect.wire_schema(&spec.name, &inlined).map_err(|err| {
            crate::providers::ProviderCapabilityError {
                provider: "anthropic".to_string(),
                capability: "tool_schema_dialect".to_string(),
                message: err.to_string(),
            }
        })? {
            Cow::Borrowed(_) => inlined,
            Cow::Owned(rewritten) => rewritten,
        };

        lowered_specs.push(NativeToolSpec {
            name: &spec.name,
            description: &spec.description,
            input_schema: final_schema,
            cache_control: None,
        });
    }

    if let Some(tail_spec) = lowered_specs.last_mut() {
        tail_spec.cache_control = Some(CacheControl::ephemeral());
    }

    Ok(Some(lowered_specs))
}

fn decode_assistant_tool_blocks(raw: &str) -> Option<Vec<NativeContentOut>> {
    let envelope = serde_json::from_str::<serde_json::Value>(raw).ok()?;
    let calls = serde_json::from_value::<Vec<ProviderToolCall>>(envelope.get("tool_calls")?.clone()).ok()?;

    let mut out = Vec::new();
    if let Some(prose) = envelope
        .get("content")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push(NativeContentOut::Text {
            text: prose.to_string(),
            cache_control: None,
        });
    }

    for call in calls {
        let parsed_input = serde_json::from_str::<serde_json::Value>(&call.arguments)
            .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new()));
        out.push(NativeContentOut::ToolUse {
            id: call.id,
            name: call.name,
            input: parsed_input,
            cache_control: None,
        });
    }
    Some(out)
}

fn decode_tool_result_turn(raw: &str) -> Option<NativeMessage> {
    let envelope = serde_json::from_str::<serde_json::Value>(raw).ok()?;
    let call_id = envelope.get("tool_call_id")?.as_str()?.to_string();
    let output_body = envelope
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();

    Some(NativeMessage {
        role: "user".to_string(),
        content: vec![NativeContentOut::ToolResult {
            tool_use_id: call_id,
            content: output_body,
            cache_control: None,
        }],
    })
}

pub(super) fn map_anthropic_history(history: &[ChatMessage]) -> (Option<SystemPrompt>, Vec<NativeMessage>) {
    let mut first_system: Option<String> = None;
    let mut turns = Vec::new();

    for entry in history {
        match entry.role.as_str() {
            "system" => {
                if first_system.is_none() {
                    first_system = Some(entry.content.clone());
                }
            }
            "assistant" => {
                let blocks = decode_assistant_tool_blocks(&entry.content).unwrap_or_else(|| {
                    vec![NativeContentOut::Text {
                        text: entry.content.clone(),
                        cache_control: None,
                    }]
                });
                turns.push(NativeMessage {
                    role: "assistant".to_string(),
                    content: blocks,
                });
            }
            "tool" => {
                if let Some(tool_turn) = decode_tool_result_turn(&entry.content) {
                    turns.push(tool_turn);
                } else {
                    turns.push(NativeMessage {
                        role: "user".to_string(),
                        content: vec![NativeContentOut::Text {
                            text: entry.content.clone(),
                            cache_control: None,
                        }],
                    });
                }
            }
            _ => {
                turns.push(NativeMessage {
                    role: "user".to_string(),
                    content: split_user_content_blocks(&entry.content),
                });
            }
        }
    }

    let system_prompt = first_system.map(|sys_text| {
        if cache_breakpoints::should_cache_system(&sys_text) {
            SystemPrompt::Blocks(vec![SystemBlock {
                block_type: "text".to_string(),
                text: sys_text,
                cache_control: Some(CacheControl::ephemeral()),
            }])
        } else {
            SystemPrompt::String(sys_text)
        }
    });

    (system_prompt, turns)
}

pub(super) fn extract_plain_text_reply(wire: ChatResponse) -> anyhow::Result<String> {
    wire.content
        .into_iter()
        .find(|blk| blk.kind == "text")
        .and_then(|blk| blk.text)
        .ok_or_else(|| anyhow::anyhow!("No response from Anthropic"))
}

pub(super) fn extract_native_chat_reply(wire: NativeChatResponse) -> ProviderChatResponse {
    let mut visible_segments = Vec::new();
    let mut thinking_segments = Vec::new();
    let mut tool_calls = Vec::new();

    for blk in wire.content {
        match blk.kind.as_str() {
            "text" => {
                if let Some(raw_text) = blk.text {
                    let trimmed = raw_text.trim();
                    if !trimmed.is_empty() {
                        visible_segments.push(trimmed.to_string());
                    }
                }
            }
            "thinking" => {
                if let Some(raw_thought) = blk.thinking.or(blk.text) {
                    let trimmed = raw_thought.trim();
                    if !trimmed.is_empty() {
                        thinking_segments.push(trimmed.to_string());
                    }
                }
            }
            "tool_use" => {
                let fn_name = blk.name.unwrap_or_default();
                if fn_name.is_empty() {
                    continue;
                }
                let args_val = blk
                    .input
                    .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
                tool_calls.push(ProviderToolCall {
                    id: blk.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                    name: fn_name,
                    arguments: args_val.to_string(),
                });
            }
            _ => {}
        }
    }

    ProviderChatResponse {
        text: (!visible_segments.is_empty()).then(|| visible_segments.join("\n")),
        tool_calls,
        reasoning_content: (!thinking_segments.is_empty()).then(|| thinking_segments.join("\n")),
    }
}
