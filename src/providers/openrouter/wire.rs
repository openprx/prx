//! OpenRouter Chat Completions wire types, `anthropic/` cache breakpoints, and usage mapping.

use crate::llm::route_decision::TokenUsage;
use crate::providers::cache_breakpoints::{self, CacheControl};
use crate::providers::traits::{ChatMessage, ChatResponse as ProviderChatResponse, ToolCall as ProviderToolCall};
use crate::tools::{ToolSchemaDialect, ToolSpec};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
pub(super) struct PlainChatRequest {
    pub(super) model: String,
    pub(super) messages: Vec<PlainMessage>,
    pub(super) temperature: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) prompt_cache_key: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct PlainMessage {
    pub(super) role: String,
    pub(super) content: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct PlainChatResponse {
    pub(super) choices: Vec<PlainChoice>,
}

#[derive(Debug, Deserialize)]
pub(super) struct PlainChoice {
    pub(super) message: PlainReplyMessage,
}

#[derive(Debug, Deserialize)]
pub(super) struct PlainReplyMessage {
    #[serde(default)]
    pub(super) content: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct UsageIncludeOption {
    pub(super) include: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct FullOpenRouterRequest {
    pub(super) model: String,
    pub(super) messages: Vec<OpenRouterWireMessage>,
    pub(super) temperature: f64,
    pub(super) stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) usage: Option<UsageIncludeOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Vec<OpenRouterToolSpec>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_choice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) prompt_cache_key: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct OpenRouterWireMessage {
    pub(super) role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) content: Option<OpenRouterContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_calls: Option<Vec<OpenRouterToolCall>>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(super) enum OpenRouterContent {
    Text(String),
    CachedBlocks(Vec<CachedTextBlock>),
    MultimodalParts(Vec<OpenRouterMultimodalPart>),
}

#[derive(Debug, Serialize)]
pub(super) struct CachedTextBlock {
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) text: String,
    pub(super) cache_control: CacheControl,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type")]
pub(super) enum OpenRouterMultimodalPart {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image_url")]
    ImageUrl { image_url: OpenRouterImageRef },
}

#[derive(Debug, Serialize)]
pub(super) struct OpenRouterImageRef {
    pub(super) url: String,
}

#[derive(Debug, Serialize)]
pub(super) struct OpenRouterToolSpec {
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) function: OpenRouterFunctionSpec,
}

#[derive(Debug, Serialize)]
pub(super) struct OpenRouterFunctionSpec {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) parameters: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct OpenRouterToolCall {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) id: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub(super) kind: Option<String>,
    pub(super) function: OpenRouterFunctionCall,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct OpenRouterFunctionCall {
    pub(super) name: String,
    pub(super) arguments: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct FullOpenRouterResponse {
    #[serde(default)]
    pub(super) id: Option<String>,
    pub(super) choices: Vec<FullOpenRouterChoice>,
    #[serde(default)]
    pub(super) usage: Option<OpenRouterUsage>,
}

#[derive(Debug, Deserialize)]
pub(super) struct FullOpenRouterChoice {
    pub(super) message: FullOpenRouterReplyMessage,
}

#[derive(Debug, Deserialize)]
pub(super) struct FullOpenRouterReplyMessage {
    #[serde(default)]
    pub(super) content: Option<String>,
    #[serde(default)]
    pub(super) reasoning_content: Option<String>,
    #[serde(default)]
    pub(super) tool_calls: Option<Vec<OpenRouterToolCall>>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct OpenRouterPromptDetails {
    #[serde(default)]
    pub(super) cached_tokens: Option<u32>,
    #[serde(default)]
    pub(super) cache_write_tokens: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct OpenRouterCompletionDetails {
    #[serde(default)]
    pub(super) reasoning_tokens: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct OpenRouterUsage {
    #[serde(default)]
    pub(super) prompt_tokens: Option<u32>,
    #[serde(default)]
    pub(super) completion_tokens: Option<u32>,
    #[serde(default)]
    pub(super) total_tokens: Option<u32>,
    #[serde(default)]
    pub(super) prompt_tokens_details: Option<OpenRouterPromptDetails>,
    #[serde(default)]
    pub(super) completion_tokens_details: Option<OpenRouterCompletionDetails>,
    #[serde(default)]
    pub(super) output_tokens_details: Option<OpenRouterCompletionDetails>,
    #[serde(default)]
    pub(super) reasoning_tokens: Option<u32>,
}

impl OpenRouterUsage {
    pub(super) fn into_token_usage(self) -> TokenUsage {
        let reasoning = self
            .completion_tokens_details
            .and_then(|d| d.reasoning_tokens)
            .or_else(|| self.output_tokens_details.and_then(|d| d.reasoning_tokens))
            .or(self.reasoning_tokens);
        let total = self.total_tokens.or_else(|| {
            self.prompt_tokens
                .zip(self.completion_tokens)
                .map(|(p, c)| p.saturating_add(c))
        });
        let cache_write = self.prompt_tokens_details.as_ref().and_then(|d| d.cache_write_tokens);
        let cache_read = self.prompt_tokens_details.and_then(|d| d.cached_tokens);

        TokenUsage::reported_with_cache(
            self.prompt_tokens,
            self.completion_tokens,
            total,
            cache_write,
            cache_read,
        )
        .with_reasoning_tokens(reasoning)
    }
}

pub(super) fn lower_openrouter_tools(
    dialect: ToolSchemaDialect,
    tools: Option<&[ToolSpec]>,
) -> anyhow::Result<Option<Vec<OpenRouterToolSpec>>> {
    let Some(specs) = tools.filter(|slice| !slice.is_empty()) else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let lowered = dialect.wire_schema(&spec.name, &spec.parameters).map_err(|err| {
            crate::providers::ProviderCapabilityError {
                provider: "openrouter".to_string(),
                capability: "tool_schema_dialect".to_string(),
                message: err.to_string(),
            }
        })?;
        out.push(OpenRouterToolSpec {
            kind: "function".to_string(),
            function: OpenRouterFunctionSpec {
                name: spec.name.clone(),
                description: spec.description.clone(),
                parameters: lowered.into_owned(),
            },
        });
    }
    Ok(Some(out))
}

fn encode_user_multimodal(raw: &str) -> OpenRouterContent {
    let (prose, image_urls) = crate::multimodal::parse_image_markers(raw);
    if image_urls.is_empty() {
        return OpenRouterContent::Text(raw.to_string());
    }

    let mut parts = Vec::with_capacity(image_urls.len().saturating_add(1));
    let trimmed = prose.trim();
    if !trimmed.is_empty() {
        parts.push(OpenRouterMultimodalPart::Text {
            text: trimmed.to_string(),
        });
    }
    for url in image_urls {
        parts.push(OpenRouterMultimodalPart::ImageUrl {
            image_url: OpenRouterImageRef { url },
        });
    }

    if parts.is_empty() {
        OpenRouterContent::Text(raw.to_string())
    } else {
        OpenRouterContent::MultimodalParts(parts)
    }
}

pub(super) fn map_openrouter_messages(history: &[ChatMessage]) -> Vec<OpenRouterWireMessage> {
    history.iter().map(encode_one_openrouter_message).collect()
}

fn encode_one_openrouter_message(msg: &ChatMessage) -> OpenRouterWireMessage {
    if msg.role == "assistant"
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&msg.content)
        && let Some(raw_calls) = parsed.get("tool_calls")
        && let Ok(calls) = serde_json::from_value::<Vec<ProviderToolCall>>(raw_calls.clone())
    {
        let wire_calls = calls
            .into_iter()
            .map(|tc| OpenRouterToolCall {
                id: Some(tc.id),
                kind: Some("function".to_string()),
                function: OpenRouterFunctionCall {
                    name: tc.name,
                    arguments: tc.arguments,
                },
            })
            .collect();
        let prose = parsed
            .get("content")
            .and_then(serde_json::Value::as_str)
            .map(|s| OpenRouterContent::Text(s.to_owned()));
        return OpenRouterWireMessage {
            role: "assistant".to_string(),
            content: prose,
            tool_call_id: None,
            tool_calls: Some(wire_calls),
        };
    }

    if msg.role == "tool"
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&msg.content)
    {
        let call_id = parsed
            .get("tool_call_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let body = parsed
            .get("content")
            .and_then(serde_json::Value::as_str)
            .map(|s| OpenRouterContent::Text(s.to_owned()));
        return OpenRouterWireMessage {
            role: "tool".to_string(),
            content: body,
            tool_call_id: call_id,
            tool_calls: None,
        };
    }

    if msg.role == "user" {
        return OpenRouterWireMessage {
            role: "user".to_string(),
            content: Some(encode_user_multimodal(&msg.content)),
            tool_call_id: None,
            tool_calls: None,
        };
    }

    OpenRouterWireMessage {
        role: msg.role.clone(),
        content: Some(OpenRouterContent::Text(msg.content.clone())),
        tool_call_id: None,
        tool_calls: None,
    }
}

pub(super) fn map_openrouter_messages_for_model(history: &[ChatMessage], model: &str) -> Vec<OpenRouterWireMessage> {
    let mut wire = map_openrouter_messages(history);
    if model.starts_with("anthropic/") {
        inject_anthropic_cache_breakpoints(history, &mut wire);
    }
    wire
}

fn inject_anthropic_cache_breakpoints(history: &[ChatMessage], wire: &mut [OpenRouterWireMessage]) {
    if let Some((orig, target)) = history
        .iter()
        .zip(wire.iter_mut())
        .find(|(orig, _)| orig.role == "system")
        && cache_breakpoints::should_cache_system(&orig.content)
    {
        promote_plain_text_to_cached(target);
    }

    let non_sys_indices: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, msg)| msg.role != "system")
        .map(|(idx, _)| idx)
        .collect();
    if !cache_breakpoints::should_cache_conversation(non_sys_indices.len()) {
        return;
    }

    let role_slice: Vec<&str> = non_sys_indices
        .iter()
        .filter_map(|idx| history.get(*idx))
        .map(|msg| msg.role.as_str())
        .collect();

    for bp_pos in cache_breakpoints::conversation_breakpoint_indices(&role_slice) {
        for wire_idx in non_sys_indices.iter().take(bp_pos + 1).rev() {
            if let Some(slot) = wire.get_mut(*wire_idx)
                && try_attach_cache_breakpoint(slot)
            {
                break;
            }
        }
    }
}

fn try_attach_cache_breakpoint(slot: &mut OpenRouterWireMessage) -> bool {
    if slot.role == "tool" && slot.tool_call_id.is_some() && slot.tool_calls.is_none() {
        return match slot.content.take() {
            Some(OpenRouterContent::Text(prose)) if !prose.is_empty() => {
                slot.content = Some(OpenRouterContent::CachedBlocks(vec![CachedTextBlock {
                    kind: "text",
                    text: prose,
                    cache_control: CacheControl::ephemeral(),
                }]));
                true
            }
            Some(already @ OpenRouterContent::CachedBlocks(_)) => {
                slot.content = Some(already);
                true
            }
            other => {
                slot.content = other;
                false
            }
        };
    }
    promote_plain_text_to_cached(slot);
    matches!(slot.content, Some(OpenRouterContent::CachedBlocks(_)))
}

fn promote_plain_text_to_cached(slot: &mut OpenRouterWireMessage) {
    if slot.tool_calls.is_some() || slot.tool_call_id.is_some() {
        return;
    }
    if !matches!(slot.role.as_str(), "system" | "user" | "assistant") {
        return;
    }
    match slot.content.take() {
        Some(OpenRouterContent::Text(prose)) if !prose.is_empty() => {
            slot.content = Some(OpenRouterContent::CachedBlocks(vec![CachedTextBlock {
                kind: "text",
                text: prose,
                cache_control: CacheControl::ephemeral(),
            }]));
        }
        other => slot.content = other,
    }
}

pub(super) fn build_openrouter_chat_response(msg: FullOpenRouterReplyMessage) -> ProviderChatResponse {
    let reasoning_content = msg
        .reasoning_content
        .as_ref()
        .filter(|val| !val.trim().is_empty())
        .cloned();
    let tool_calls = msg
        .tool_calls
        .unwrap_or_default()
        .into_iter()
        .map(|tc| ProviderToolCall {
            id: tc.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            name: tc.function.name,
            arguments: tc.function.arguments,
        })
        .collect();

    ProviderChatResponse {
        text: msg.content,
        tool_calls,
        reasoning_content,
    }
}
