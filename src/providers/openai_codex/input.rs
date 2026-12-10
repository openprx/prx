use crate::multimodal;
use crate::providers::traits::{ChatMessage, ToolCall as ProviderToolCall};
use serde::Serialize;
use serde_json::Value;

use super::{DEFAULT_CODEX_INSTRUCTIONS, first_nonempty, sanitize_codex_tool_name};

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(super) enum ResponsesInputItem {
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

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "type")]
pub(super) enum ResponsesInputContent {
    #[serde(rename = "input_text")]
    InputText { text: String },
    #[serde(rename = "output_text")]
    OutputText { text: String },
    #[serde(rename = "input_image")]
    InputImage { image_url: String },
}

/// Convert one user message payload into OpenAI `/v1/responses` content items.
///
/// Live `[IMAGE:...]` markers are extracted via [`multimodal::parse_image_markers`]
/// into structured `input_image` blocks (`{"type": "input_image", "image_url": ...}`),
/// keeping the surrounding prose in `input_text` with zero `[IMAGE:` marker leakage.
pub(super) fn build_user_input_content(content: &str) -> Vec<ResponsesInputContent> {
    let (cleaned_text, image_refs) = multimodal::parse_image_markers(content);
    if image_refs.is_empty() {
        return vec![ResponsesInputContent::InputText {
            text: content.to_string(),
        }];
    }

    let mut parts = Vec::with_capacity(image_refs.len().saturating_add(1));
    let trimmed = cleaned_text.trim();
    if !trimmed.is_empty() {
        parts.push(ResponsesInputContent::InputText {
            text: trimmed.to_string(),
        });
    }
    for image_url in image_refs {
        parts.push(ResponsesInputContent::InputImage { image_url });
    }

    if parts.is_empty() {
        vec![ResponsesInputContent::InputText {
            text: content.to_string(),
        }]
    } else {
        parts
    }
}

pub(super) fn build_single_user_responses_input(message: &str) -> Vec<ResponsesInputItem> {
    vec![ResponsesInputItem::Message {
        role: "user".to_string(),
        content: build_user_input_content(message),
    }]
}

pub(super) fn build_responses_input(messages: &[ChatMessage]) -> (String, Vec<ResponsesInputItem>) {
    let mut system_parts: Vec<&str> = Vec::new();
    let mut input: Vec<ResponsesInputItem> = Vec::new();

    for msg in messages {
        match msg.role.as_str() {
            "system" => system_parts.push(&msg.content),
            "user" => {
                input.push(ResponsesInputItem::Message {
                    role: "user".to_string(),
                    content: build_user_input_content(&msg.content),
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
                                    content: vec![ResponsesInputContent::OutputText { text }],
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
                    content: vec![ResponsesInputContent::OutputText {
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
