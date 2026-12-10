//! AWS Bedrock Converse API wire DTOs, prompt-cache markers, and usage parsing.

use crate::llm::route_decision::TokenUsage;
use crate::providers::traits::{ChatMessage, ChatResponse as ProviderChatResponse, ToolCall as ProviderToolCall};
use crate::tools::{ToolSchemaDialect, ToolSpec};
use serde::{Deserialize, Serialize};

pub(super) const CONVERSE_DEFAULT_MAX_TOKENS: u32 = 4096;
const SYSTEM_CACHE_THRESHOLD_BYTES: usize = 3072;
const CONVERSATION_CACHE_MIN_NON_SYSTEM_TURNS: usize = 4;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConverseRequest {
    pub(super) messages: Vec<ConverseMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) system: Option<Vec<SystemBlock>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) inference_config: Option<InferenceConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_config: Option<ToolConfig>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ConverseMessage {
    pub(super) role: String,
    pub(super) content: Vec<ContentBlock>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum ContentBlock {
    Text(TextBlock),
    ToolUse(ToolUseWrapper),
    ToolResult(ToolResultWrapper),
    CachePointBlock(CachePointWrapper),
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct TextBlock {
    pub(super) text: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ToolUseWrapper {
    pub(super) tool_use: ToolUseBlock,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ToolUseBlock {
    pub(super) tool_use_id: String,
    pub(super) name: String,
    pub(super) input: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ToolResultWrapper {
    pub(super) tool_result: ToolResultBlock,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ToolResultBlock {
    pub(super) tool_use_id: String,
    pub(super) content: Vec<ToolResultContent>,
    pub(super) status: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ToolResultContent {
    pub(super) text: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CachePointWrapper {
    pub(super) cache_point: CachePoint,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct CachePoint {
    #[serde(rename = "type")]
    pub(super) cache_type: String,
}

impl CachePoint {
    pub(super) fn default_cache() -> Self {
        Self {
            cache_type: "default".to_string(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(super) enum SystemBlock {
    Text(TextBlock),
    CachePoint(CachePointWrapper),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InferenceConfig {
    pub(super) max_tokens: u32,
    pub(super) temperature: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ToolConfig {
    pub(super) tools: Vec<ToolDefinition>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ToolDefinition {
    pub(super) tool_spec: ToolSpecDef,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ToolSpecDef {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) input_schema: InputSchema,
}

#[derive(Debug, Serialize)]
pub(super) struct InputSchema {
    pub(super) json: serde_json::Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConverseResponse {
    #[serde(default)]
    pub(super) output: Option<ConverseOutput>,
    #[serde(default, rename = "stopReason")]
    pub(super) _stop_reason: Option<String>,
    #[serde(default)]
    pub(super) usage: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ConverseOutput {
    #[serde(default)]
    pub(super) message: Option<ConverseOutputMessage>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ConverseOutputMessage {
    #[serde(rename = "role")]
    pub(super) _role: String,
    pub(super) content: Vec<ResponseContentBlock>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum ResponseContentBlock {
    ToolUse(ResponseToolUseWrapper),
    Text(TextBlock),
    Other(serde_json::Value),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ResponseToolUseWrapper {
    pub(super) tool_use: ToolUseBlock,
}

pub(super) const fn system_qualifies_for_cache(prompt: &str) -> bool {
    prompt.len() > SYSTEM_CACHE_THRESHOLD_BYTES
}

pub(super) fn history_qualifies_for_cache(history: &[ChatMessage]) -> bool {
    history.iter().filter(|item| item.role != "system").count() > CONVERSATION_CACHE_MIN_NON_SYSTEM_TURNS
}

pub(super) fn split_history_for_converse(history: &[ChatMessage]) -> (Option<Vec<SystemBlock>>, Vec<ConverseMessage>) {
    let mut sys_blocks = Vec::new();
    let mut turns = Vec::new();

    for entry in history {
        match entry.role.as_str() {
            "system" => {
                if sys_blocks.is_empty() {
                    sys_blocks.push(SystemBlock::Text(TextBlock {
                        text: entry.content.clone(),
                    }));
                }
            }
            "assistant" => {
                let blocks = decode_assistant_blocks(&entry.content).unwrap_or_else(|| {
                    vec![ContentBlock::Text(TextBlock {
                        text: entry.content.clone(),
                    })]
                });
                turns.push(ConverseMessage {
                    role: "assistant".to_string(),
                    content: blocks,
                });
            }
            "tool" => {
                if let Some(tool_turn) = decode_tool_result_turn(&entry.content) {
                    turns.push(tool_turn);
                } else {
                    turns.push(ConverseMessage {
                        role: "user".to_string(),
                        content: vec![ContentBlock::Text(TextBlock {
                            text: entry.content.clone(),
                        })],
                    });
                }
            }
            _ => {
                turns.push(ConverseMessage {
                    role: "user".to_string(),
                    content: vec![ContentBlock::Text(TextBlock {
                        text: entry.content.clone(),
                    })],
                });
            }
        }
    }

    let system_opt = (!sys_blocks.is_empty()).then_some(sys_blocks);
    (system_opt, turns)
}

fn decode_assistant_blocks(raw_content: &str) -> Option<Vec<ContentBlock>> {
    let envelope = serde_json::from_str::<serde_json::Value>(raw_content).ok()?;
    let calls = serde_json::from_value::<Vec<ProviderToolCall>>(envelope.get("tool_calls")?.clone()).ok()?;

    let mut out = Vec::new();
    if let Some(prose) = envelope
        .get("content")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|val| !val.is_empty())
    {
        out.push(ContentBlock::Text(TextBlock {
            text: prose.to_string(),
        }));
    }

    for call in calls {
        let parsed_input = serde_json::from_str::<serde_json::Value>(&call.arguments)
            .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new()));
        out.push(ContentBlock::ToolUse(ToolUseWrapper {
            tool_use: ToolUseBlock {
                tool_use_id: call.id,
                name: call.name,
                input: parsed_input,
            },
        }));
    }
    Some(out)
}

fn decode_tool_result_turn(raw_content: &str) -> Option<ConverseMessage> {
    let envelope = serde_json::from_str::<serde_json::Value>(raw_content).ok()?;
    let call_id = envelope.get("tool_call_id")?.as_str()?.to_string();
    let output_text = envelope
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();

    Some(ConverseMessage {
        role: "user".to_string(),
        content: vec![ContentBlock::ToolResult(ToolResultWrapper {
            tool_result: ToolResultBlock {
                tool_use_id: call_id,
                content: vec![ToolResultContent { text: output_text }],
                status: "success".to_string(),
            },
        })],
    })
}

pub(super) fn lower_tools_for_converse(
    dialect: ToolSchemaDialect,
    tools: Option<&[ToolSpec]>,
) -> anyhow::Result<Option<ToolConfig>> {
    let Some(specs) = tools.filter(|slice| !slice.is_empty()) else {
        return Ok(None);
    };
    let mut definitions = Vec::with_capacity(specs.len());
    for spec in specs {
        let lowered = dialect.wire_schema(&spec.name, &spec.parameters).map_err(|err| {
            crate::providers::ProviderCapabilityError {
                provider: "bedrock".to_string(),
                capability: "tool_schema_dialect".to_string(),
                message: err.to_string(),
            }
        })?;
        definitions.push(ToolDefinition {
            tool_spec: ToolSpecDef {
                name: spec.name.clone(),
                description: spec.description.clone(),
                input_schema: InputSchema {
                    json: lowered.into_owned(),
                },
            },
        });
    }
    Ok(Some(ToolConfig { tools: definitions }))
}

pub(super) fn assemble_converse_request(
    dialect: ToolSchemaDialect,
    messages: &[ChatMessage],
    tools: Option<&[ToolSpec]>,
    temperature: f64,
) -> anyhow::Result<ConverseRequest> {
    let (raw_system, mut converse_turns) = split_history_for_converse(messages);

    let system = raw_system.map(|mut blocks| {
        let cacheable = blocks
            .iter()
            .any(|blk| matches!(blk, SystemBlock::Text(tb) if system_qualifies_for_cache(&tb.text)));
        if cacheable {
            blocks.push(SystemBlock::CachePoint(CachePointWrapper {
                cache_point: CachePoint::default_cache(),
            }));
        }
        blocks
    });

    if history_qualifies_for_cache(messages)
        && let Some(tail_turn) = converse_turns.last_mut()
    {
        tail_turn.content.push(ContentBlock::CachePointBlock(CachePointWrapper {
            cache_point: CachePoint::default_cache(),
        }));
    }

    Ok(ConverseRequest {
        messages: converse_turns,
        system,
        inference_config: Some(InferenceConfig {
            max_tokens: CONVERSE_DEFAULT_MAX_TOKENS,
            temperature,
        }),
        tool_config: lower_tools_for_converse(dialect, tools)?,
    })
}

pub(super) fn extract_converse_chat_response(wire: ConverseResponse) -> ProviderChatResponse {
    let mut prose_segments = Vec::new();
    let mut invocations = Vec::new();

    if let Some(out) = wire.output
        && let Some(msg) = out.message
    {
        for item in msg.content {
            match item {
                ResponseContentBlock::Text(tb) => {
                    let trimmed = tb.text.trim();
                    if !trimmed.is_empty() {
                        prose_segments.push(trimmed.to_string());
                    }
                }
                ResponseContentBlock::ToolUse(wrapped) => {
                    if !wrapped.tool_use.name.is_empty() {
                        invocations.push(ProviderToolCall {
                            id: wrapped.tool_use.tool_use_id,
                            name: wrapped.tool_use.name,
                            arguments: wrapped.tool_use.input.to_string(),
                        });
                    }
                }
                ResponseContentBlock::Other(unrecognized) => {
                    tracing::debug!(
                        block_kinds = ?unrecognized.as_object().map(|map| map.keys().collect::<Vec<_>>()),
                        "bedrock: ignoring unhandled response content block variant"
                    );
                }
            }
        }
    }

    ProviderChatResponse {
        text: (!prose_segments.is_empty()).then(|| prose_segments.join("\n")),
        tool_calls: invocations,
        reasoning_content: None,
    }
}

pub(super) fn parse_bedrock_usage(usage_obj: Option<&serde_json::Value>) -> Option<TokenUsage> {
    let raw = usage_obj?;
    let read_u32 = |field: &str| -> Option<u32> {
        raw.get(field)
            .and_then(serde_json::Value::as_u64)
            .and_then(|num| u32::try_from(num).ok())
    };

    let input = read_u32("inputTokens");
    let output = read_u32("outputTokens");
    let total = read_u32("totalTokens").or_else(|| input.zip(output).map(|(i, o)| i.saturating_add(o)));
    let cache_write = read_u32("cacheWriteInputTokens");
    let cache_read = read_u32("cacheReadInputTokens");

    if input.is_none() && output.is_none() && total.is_none() && cache_write.is_none() && cache_read.is_none() {
        return None;
    }

    Some(TokenUsage::reported_with_cache(
        input,
        output,
        total,
        cache_write,
        cache_read,
    ))
}
