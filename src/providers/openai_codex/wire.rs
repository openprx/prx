//! OpenAI `/v1/responses` wire types, tool sanitization, and parameter resolution for Codex.

use super::input::ResponsesInputItem;
use crate::providers::traits::ToolCall as ProviderToolCall;
use crate::tools::{ToolSchemaDialect, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

pub(super) const DEFAULT_CODEX_INSTRUCTIONS: &str = "You are OpenPRX, a concise and helpful coding assistant.";

#[derive(Debug, Serialize)]
pub(super) struct ResponsesRequest {
    pub(super) model: String,
    pub(super) input: Vec<ResponsesInputItem>,
    pub(super) instructions: String,
    pub(super) store: bool,
    pub(super) stream: bool,
    pub(super) text: ResponsesTextOptions,
    pub(super) reasoning: ResponsesReasoningOptions,
    pub(super) include: Vec<String>,
    pub(super) tool_choice: String,
    pub(super) parallel_tool_calls: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Vec<Value>>,
}

#[derive(Debug, Serialize)]
pub(super) struct ResponsesTextOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) verbosity: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct ResponsesReasoningOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) effort: Option<String>,
    pub(super) summary: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct ResponsesResponse {
    #[serde(default)]
    pub(super) output: Vec<ResponsesOutputItem>,
    #[serde(default)]
    pub(super) output_text: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub(super) enum ResponsesOutputItem {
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
pub(super) struct ResponsesContent {
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    pub(super) text: Option<String>,
}

pub(super) fn first_nonempty(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub(super) fn preserve_nonempty(raw: Option<&str>) -> Option<String> {
    let slice = raw?;
    (!slice.is_empty()).then(|| slice.to_string())
}

pub(super) fn resolve_instructions(system_prompt: Option<&str>) -> String {
    first_nonempty(system_prompt).unwrap_or_else(|| DEFAULT_CODEX_INSTRUCTIONS.to_string())
}

pub(super) fn bare_model_name(model_id: &str) -> &str {
    model_id.rsplit('/').next().unwrap_or(model_id)
}

pub(super) fn request_options(
    model_id: &str,
    explicit_effort: Option<String>,
) -> (ResponsesTextOptions, ResponsesReasoningOptions) {
    let clean_model = bare_model_name(model_id);
    let has_catalog_parameters = crate::providers::catalog::ReleaseCatalog::embedded_ref().is_ok_and(|cat| {
        cat.model(&crate::providers::ProviderId::of("openai-codex"), clean_model)
            .is_some_and(|entry| !entry.parameters.is_empty())
    });
    let use_legacy_defaults = !has_catalog_parameters;

    (
        ResponsesTextOptions {
            verbosity: use_legacy_defaults.then(|| "medium".to_string()),
        },
        ResponsesReasoningOptions {
            effort: explicit_effort.or_else(|| use_legacy_defaults.then(|| "xhigh".to_string())),
            summary: "auto".to_string(),
        },
    )
}

pub(super) fn extract_responses_text(wire: &ResponsesResponse) -> Option<String> {
    if let Some(direct) = first_nonempty(wire.output_text.as_deref()) {
        return Some(direct);
    }

    for item in &wire.output {
        if let ResponsesOutputItem::Message { content } = item {
            for block in content {
                if block.kind.as_deref() == Some("output_text")
                    && let Some(prose) = first_nonempty(block.text.as_deref())
                {
                    return Some(prose);
                }
            }
        }
    }

    for item in &wire.output {
        if let ResponsesOutputItem::Message { content } = item {
            for block in content {
                if let Some(prose) = first_nonempty(block.text.as_deref()) {
                    return Some(prose);
                }
            }
        }
    }

    None
}

pub(super) fn lower_codex_tools(
    dialect: ToolSchemaDialect,
    tools: Option<&[ToolSpec]>,
) -> anyhow::Result<Option<Vec<Value>>> {
    let Some(specs) = tools else {
        return Ok(None);
    };
    let mut lowered_list = Vec::with_capacity(specs.len());
    for spec in specs {
        let schema = dialect.wire_schema(&spec.name, &spec.parameters).map_err(|err| {
            crate::providers::ProviderCapabilityError {
                provider: "openai-codex".to_string(),
                capability: "tool_schema_dialect".to_string(),
                message: err.to_string(),
            }
        })?;
        lowered_list.push(serde_json::json!({
            "type": "function",
            "name": spec.name,
            "description": spec.description,
            "parameters": schema,
        }));
    }
    Ok(Some(lowered_list))
}

pub(super) fn sanitize_codex_tool_name(raw_name: &str) -> String {
    raw_name.replace('.', "_")
}

pub(super) fn sanitize_codex_tools(
    raw_tools: Option<Vec<Value>>,
) -> anyhow::Result<(Option<Vec<Value>>, HashMap<String, String>)> {
    let mut reverse_names = HashMap::new();
    let Some(entries) = raw_tools else {
        return Ok((None, reverse_names));
    };

    let mut cleaned = Vec::with_capacity(entries.len());
    for mut item in entries {
        let Some(map) = item.as_object_mut() else {
            cleaned.push(item);
            continue;
        };
        let Some(orig_name) = map.get("name").and_then(Value::as_str) else {
            cleaned.push(item);
            continue;
        };

        let safe_name = sanitize_codex_tool_name(orig_name);
        if safe_name != orig_name {
            tracing::warn!(
                original_tool_name = orig_name,
                sanitized_tool_name = safe_name,
                "OpenAI Codex tool name rewritten to conform to identifier pattern"
            );
            if let Some(conflict) = reverse_names.insert(safe_name.clone(), orig_name.to_string())
                && conflict != orig_name
            {
                anyhow::bail!(
                    "Tool name collision after sanitization: '{conflict}' and '{orig_name}' both map to '{safe_name}'"
                );
            }
            map.insert("name".to_string(), Value::String(safe_name));
        }
        cleaned.push(item);
    }

    Ok((Some(cleaned), reverse_names))
}

pub(super) fn validate_raw_function_tool(spec: Value) -> anyhow::Result<Value> {
    if spec.get("type").and_then(Value::as_str) == Some("function") {
        Ok(spec)
    } else {
        anyhow::bail!("Invalid OpenAI Codex tool specification: expected type='function'")
    }
}

pub(super) fn extract_tool_calls(
    wire: &ResponsesResponse,
    reverse_names: &HashMap<String, String>,
) -> Vec<ProviderToolCall> {
    let mut calls = Vec::new();
    for item in &wire.output {
        if let ResponsesOutputItem::FunctionCall {
            call_id,
            name,
            arguments,
        } = item
        {
            let Some(trimmed_name) = name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let restored = reverse_names
                .get(trimmed_name)
                .cloned()
                .unwrap_or_else(|| trimmed_name.to_string());
            calls.push(ProviderToolCall {
                id: call_id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                name: restored,
                arguments: arguments.clone().unwrap_or_else(|| "{}".to_string()),
            });
        }
    }
    calls
}

pub(super) fn carries_semantic_content(wire: &ResponsesResponse) -> bool {
    extract_responses_text(wire).is_some() || !extract_tool_calls(wire, &HashMap::new()).is_empty()
}
