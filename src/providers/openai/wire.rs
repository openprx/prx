//! OpenAI Chat Completions wire schemas, multimodal user parts, and token usage mapping.

use crate::llm::route_decision::TokenUsage;
use crate::providers::traits::{ChatMessage, ChatResponse as ProviderChatResponse, ToolCall as ProviderToolCall};
use crate::tools::{ToolSchemaDialect, ToolSpec};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize)]
pub(super) struct ChatRequest {
    pub(super) model: String,
    pub(super) messages: Vec<Message>,
    pub(super) temperature: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) prompt_cache_key: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct Message {
    pub(super) role: String,
    pub(super) content: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct ChatResponse {
    pub(super) choices: Vec<Choice>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Choice {
    pub(super) message: ResponseMessage,
}

#[derive(Debug, Deserialize)]
pub(super) struct ResponseMessage {
    #[serde(default)]
    pub(super) content: Option<String>,
    #[serde(default)]
    pub(super) reasoning_content: Option<String>,
}

impl ResponseMessage {
    pub(super) fn visible_content(&self) -> String {
        self.content.clone().unwrap_or_default()
    }

    pub(super) fn reasoning(&self) -> Option<String> {
        let raw = self.reasoning_content.as_ref()?;
        (!raw.trim().is_empty()).then(|| raw.clone())
    }
}

#[derive(Debug, Serialize)]
pub(super) struct NativeChatRequest {
    pub(super) model: String,
    pub(super) messages: Vec<NativeMessage>,
    pub(super) temperature: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Vec<NativeToolSpec>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_choice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) prompt_cache_key: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct StreamUsageOptions {
    pub(super) include_usage: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct StreamingChatRequest {
    pub(super) model: String,
    pub(super) messages: Vec<NativeMessage>,
    pub(super) temperature: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Vec<NativeToolSpec>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_choice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) prompt_cache_key: Option<String>,
    pub(super) stream: bool,
    pub(super) stream_options: StreamUsageOptions,
}

#[derive(Debug, Serialize)]
pub(super) struct NativeMessage {
    pub(super) role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) content: Option<NativeMessageContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_calls: Option<Vec<NativeToolCall>>,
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

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct NativeToolSpec {
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) function: NativeToolFunctionSpec,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct NativeToolFunctionSpec {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) parameters: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct NativeToolCall {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) id: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub(super) kind: Option<String>,
    pub(super) function: NativeFunctionCall,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct NativeFunctionCall {
    pub(super) name: String,
    pub(super) arguments: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct NativeChatResponse {
    #[serde(default)]
    pub(super) id: Option<String>,
    pub(super) choices: Vec<NativeChoice>,
    #[serde(default)]
    pub(super) usage: Option<OpenAiUsage>,
}

#[derive(Debug, Deserialize)]
pub(super) struct NativeChoice {
    pub(super) message: NativeResponseMessage,
}

#[derive(Debug, Deserialize)]
pub(super) struct NativeResponseMessage {
    #[serde(default)]
    pub(super) content: Option<String>,
    #[serde(default)]
    pub(super) reasoning_content: Option<String>,
    #[serde(default)]
    pub(super) tool_calls: Option<Vec<NativeToolCall>>,
}

impl NativeResponseMessage {
    pub(super) fn visible_content(&self) -> Option<String> {
        let raw = self.content.as_ref()?;
        (!raw.is_empty()).then(|| raw.clone())
    }

    pub(super) fn reasoning(&self) -> Option<String> {
        let raw = self.reasoning_content.as_ref()?;
        (!raw.trim().is_empty()).then(|| raw.clone())
    }
}

fn tolerant_optional_u32<'de, D>(deserializer: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(raw.and_then(|v| v.as_u64()).and_then(|n| u32::try_from(n).ok()))
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub(super) struct OpenAiPromptTokenDetails {
    #[serde(default, deserialize_with = "tolerant_optional_u32")]
    pub(super) cached_tokens: Option<u32>,
    #[serde(default, deserialize_with = "tolerant_optional_u32")]
    pub(super) cache_write_tokens: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub(super) struct OpenAiCompletionTokenDetails {
    #[serde(default, deserialize_with = "tolerant_optional_u32")]
    pub(super) reasoning_tokens: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub(super) struct OpenAiUsage {
    #[serde(default, deserialize_with = "tolerant_optional_u32")]
    pub(super) prompt_tokens: Option<u32>,
    #[serde(default, deserialize_with = "tolerant_optional_u32")]
    pub(super) completion_tokens: Option<u32>,
    #[serde(default, deserialize_with = "tolerant_optional_u32")]
    pub(super) total_tokens: Option<u32>,
    #[serde(default)]
    pub(super) prompt_tokens_details: Option<OpenAiPromptTokenDetails>,
    #[serde(default)]
    pub(super) completion_tokens_details: Option<OpenAiCompletionTokenDetails>,
    #[serde(default)]
    pub(super) output_tokens_details: Option<OpenAiCompletionTokenDetails>,
    #[serde(default, deserialize_with = "tolerant_optional_u32")]
    pub(super) reasoning_tokens: Option<u32>,
}

impl OpenAiUsage {
    pub(super) fn into_reported(self) -> Option<TokenUsage> {
        let computed_total = self.total_tokens.or_else(|| {
            self.prompt_tokens
                .zip(self.completion_tokens)
                .map(|(p, c)| p.saturating_add(c))
        });
        if computed_total.is_none() && (self.prompt_tokens.is_none() || self.completion_tokens.is_none()) {
            return None;
        }

        let reasoning = self
            .completion_tokens_details
            .and_then(|d| d.reasoning_tokens)
            .or_else(|| self.output_tokens_details.and_then(|d| d.reasoning_tokens))
            .or(self.reasoning_tokens);
        let cache_write = self.prompt_tokens_details.and_then(|d| d.cache_write_tokens);
        let cache_read = self.prompt_tokens_details.and_then(|d| d.cached_tokens);

        Some(
            TokenUsage::reported_with_cache(
                self.prompt_tokens,
                self.completion_tokens,
                computed_total,
                cache_write,
                cache_read,
            )
            .with_reasoning_tokens(reasoning),
        )
    }
}

pub(super) fn parse_native_tool_spec(raw: serde_json::Value) -> anyhow::Result<NativeToolSpec> {
    let decoded: NativeToolSpec =
        serde_json::from_value(raw).map_err(|err| anyhow::anyhow!("Invalid OpenAI tool specification: {err}"))?;
    if decoded.kind != "function" {
        anyhow::bail!(
            "Invalid OpenAI tool specification: unsupported tool type '{}', expected 'function'",
            decoded.kind
        );
    }
    Ok(decoded)
}

pub(super) fn lower_openai_tools(
    dialect: ToolSchemaDialect,
    tools: Option<&[ToolSpec]>,
) -> anyhow::Result<Option<Vec<NativeToolSpec>>> {
    let Some(specs) = tools.filter(|slice| !slice.is_empty()) else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let lowered = dialect.wire_schema(&spec.name, &spec.parameters).map_err(|err| {
            crate::providers::ProviderCapabilityError {
                provider: "openai".to_string(),
                capability: "tool_schema_dialect".to_string(),
                message: err.to_string(),
            }
        })?;
        out.push(NativeToolSpec {
            kind: "function".to_string(),
            function: NativeToolFunctionSpec {
                name: spec.name.clone(),
                description: spec.description.clone(),
                parameters: lowered.into_owned(),
            },
        });
    }
    Ok(Some(out))
}

pub(super) fn encode_user_multimodal_content(raw: &str) -> NativeMessageContent {
    let (prose, image_urls) = crate::multimodal::parse_image_markers(raw);
    if image_urls.is_empty() {
        return NativeMessageContent::Text(raw.to_string());
    }

    let mut parts = Vec::with_capacity(image_urls.len().saturating_add(1));
    let trimmed = prose.trim();
    if !trimmed.is_empty() {
        parts.push(NativeContentPart::Text {
            text: trimmed.to_string(),
        });
    }
    for url in image_urls {
        parts.push(NativeContentPart::ImageUrl {
            image_url: NativeImageUrl { url },
        });
    }

    if parts.is_empty() {
        NativeMessageContent::Text(raw.to_string())
    } else {
        NativeMessageContent::Parts(parts)
    }
}

pub(super) fn map_openai_messages(history: &[ChatMessage]) -> Vec<NativeMessage> {
    history.iter().map(encode_one_openai_message).collect()
}

fn encode_one_openai_message(msg: &ChatMessage) -> NativeMessage {
    if msg.role == "assistant"
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&msg.content)
        && let Some(raw_calls) = parsed.get("tool_calls")
        && let Ok(calls) = serde_json::from_value::<Vec<ProviderToolCall>>(raw_calls.clone())
    {
        let wire_calls = calls
            .into_iter()
            .map(|tc| NativeToolCall {
                id: Some(tc.id),
                kind: Some("function".to_string()),
                function: NativeFunctionCall {
                    name: tc.name,
                    arguments: tc.arguments,
                },
            })
            .collect();
        let prose = parsed
            .get("content")
            .and_then(serde_json::Value::as_str)
            .map(|s| NativeMessageContent::Text(s.to_owned()));
        return NativeMessage {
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
            .map(|s| NativeMessageContent::Text(s.to_owned()));
        return NativeMessage {
            role: "tool".to_string(),
            content: body,
            tool_call_id: call_id,
            tool_calls: None,
        };
    }

    if msg.role == "user" {
        return NativeMessage {
            role: "user".to_string(),
            content: Some(encode_user_multimodal_content(&msg.content)),
            tool_call_id: None,
            tool_calls: None,
        };
    }

    NativeMessage {
        role: msg.role.clone(),
        content: Some(NativeMessageContent::Text(msg.content.clone())),
        tool_call_id: None,
        tool_calls: None,
    }
}

pub(super) fn build_provider_chat_response(msg: NativeResponseMessage) -> ProviderChatResponse {
    let reasoning_content = msg.reasoning();
    let text = msg.visible_content();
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
        text,
        tool_calls,
        reasoning_content,
    }
}
