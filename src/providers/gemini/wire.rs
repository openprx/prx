//! Gemini REST wire structures, multimodal/tool message mapping, and usage extraction.

use crate::llm::route_decision::{ProviderUsageAccumulator, TokenUsage};
use crate::multimodal;
use crate::providers::traits::{ChatMessage, ChatResponse, ToolCall};
use crate::tools::{ToolSchemaDialect, ToolSpec};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub(super) const GEMINI_DEFAULT_MAX_OUTPUT_TOKENS: u32 = 8192;

/// Google Gemini inference adapter.
pub struct GeminiProvider {
    pub(super) auth: Option<GeminiAuth>,
}

/// Resolved Gemini authentication material.
#[derive(Debug)]
pub(super) enum GeminiAuth {
    ExplicitKey(String),
    OAuthToken(String),
}

impl GeminiAuth {
    pub(super) const fn uses_query_key(&self) -> bool {
        matches!(self, Self::ExplicitKey(_))
    }

    pub(super) const fn is_retired_cli_oauth(&self) -> bool {
        matches!(self, Self::OAuthToken(_))
    }

    pub(super) fn credential(&self) -> &str {
        match self {
            Self::ExplicitKey(val) | Self::OAuthToken(val) => val,
        }
    }
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct GenerateContentRequest {
    pub(super) contents: Vec<Content>,
    #[serde(rename = "systemInstruction", skip_serializing_if = "Option::is_none")]
    pub(super) system_instruction: Option<Content>,
    #[serde(rename = "generationConfig")]
    pub(super) generation_config: GenerationConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Vec<GeminiToolGroup>>,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct Content {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) role: Option<String>,
    pub(super) parts: Vec<RequestPart>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(untagged)]
pub(super) enum RequestPart {
    Text {
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    InlineData {
        inline_data: InlineData,
    },
    #[serde(rename_all = "camelCase")]
    FunctionCall {
        function_call: RequestFunctionCall,
        #[serde(skip_serializing_if = "Option::is_none")]
        thought_signature: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    FunctionResponse {
        function_response: FunctionResponse,
    },
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct InlineData {
    pub(super) mime_type: String,
    pub(super) data: String,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct RequestFunctionCall {
    pub(super) name: String,
    pub(super) args: serde_json::Value,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct FunctionResponse {
    pub(super) name: String,
    pub(super) response: serde_json::Value,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct GeminiToolGroup {
    #[serde(rename = "functionDeclarations")]
    pub(super) function_declarations: Vec<GeminiFunctionDeclaration>,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct GeminiFunctionDeclaration {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) parameters: serde_json::Value,
}

#[derive(Debug, Serialize, Clone)]
pub(super) struct GenerationConfig {
    pub(super) temperature: f64,
    #[serde(rename = "maxOutputTokens")]
    pub(super) max_output_tokens: u32,
}

#[derive(Debug, Deserialize)]
pub(super) struct GenerateContentResponse {
    #[serde(rename = "responseId", default)]
    pub(super) response_id: Option<String>,
    pub(super) candidates: Option<Vec<Candidate>>,
    pub(super) error: Option<ApiError>,
    #[serde(rename = "usageMetadata", default)]
    pub(super) usage_metadata: Option<serde_json::Value>,
    #[serde(default)]
    pub(super) response: Option<Box<Self>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Candidate {
    pub(super) content: CandidateContent,
}

#[derive(Debug, Deserialize)]
pub(super) struct CandidateContent {
    pub(super) parts: Vec<ResponsePart>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ResponsePart {
    pub(super) text: Option<String>,
    #[serde(rename = "thoughtSignature", default)]
    pub(super) thought_signature: Option<String>,
    #[serde(rename = "functionCall", default)]
    pub(super) function_call: Option<FunctionCall>,
}

#[derive(Debug, Deserialize)]
pub(super) struct FunctionCall {
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) args: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ApiError {
    pub(super) message: String,
}

impl GenerateContentResponse {
    pub(super) fn into_effective_response(self) -> Self {
        match self.response {
            Some(wrapped) => *wrapped,
            None => self,
        }
    }
}

pub(super) fn encode_gemini_call_id(thought_sig: Option<&str>) -> String {
    let fresh = uuid::Uuid::new_v4();
    thought_sig.map_or_else(|| fresh.to_string(), |sig| format!("gemini:{sig}:{fresh}"))
}

pub(super) fn decode_thought_signature(call_id: &str) -> Option<String> {
    let rest = call_id.strip_prefix("gemini:")?;
    let (sig, _) = rest.rsplit_once(':')?;
    (!sig.is_empty()).then(|| sig.to_string())
}

pub(super) fn map_gemini_history(history: &[ChatMessage]) -> (Option<Content>, Vec<Content>) {
    let mut sys_chunks: Vec<&str> = Vec::new();
    let mut turns: Vec<Content> = Vec::new();
    let mut call_names = HashMap::<String, String>::new();

    for entry in history {
        match entry.role.as_str() {
            "system" => sys_chunks.push(&entry.content),
            "user" => turns.push(Content {
                role: Some("user".to_string()),
                parts: encode_user_message_parts(&entry.content),
            }),
            "assistant" => {
                let model_parts = encode_assistant_message_parts(&entry.content, &mut call_names);
                turns.push(Content {
                    role: Some("model".to_string()),
                    parts: model_parts,
                });
            }
            "tool" => {
                let response_part = encode_tool_response_part(&entry.content, &call_names);
                turns.push(Content {
                    role: Some("user".to_string()),
                    parts: vec![response_part],
                });
            }
            _ => {}
        }
    }

    let sys_instruction = (!sys_chunks.is_empty()).then(|| Content {
        role: None,
        parts: vec![RequestPart::Text {
            text: sys_chunks.join("\n\n"),
        }],
    });

    (sys_instruction, turns)
}

pub(super) fn encode_user_message_parts(raw: &str) -> Vec<RequestPart> {
    let (stripped_prose, markers) = multimodal::parse_image_markers(raw);
    if markers.is_empty() {
        return vec![RequestPart::Text { text: raw.to_string() }];
    }

    let mut items = Vec::new();
    let trimmed = stripped_prose.trim();
    if !trimmed.is_empty() {
        items.push(RequestPart::Text {
            text: trimmed.to_string(),
        });
    }

    for marker in markers {
        let Some(after_scheme) = marker.strip_prefix("data:") else {
            items.push(RequestPart::Text {
                text: format!("[IMAGE:{marker}]"),
            });
            continue;
        };
        let Some((mime, b64_payload)) = after_scheme.split_once(";base64,") else {
            items.push(RequestPart::Text {
                text: format!("[IMAGE:{marker}]"),
            });
            continue;
        };
        let compact_b64: String = b64_payload.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
        items.push(RequestPart::InlineData {
            inline_data: InlineData {
                mime_type: mime.to_string(),
                data: compact_b64,
            },
        });
    }

    if items.is_empty() {
        vec![RequestPart::Text { text: raw.to_string() }]
    } else {
        items
    }
}

fn encode_assistant_message_parts(raw: &str, call_names: &mut HashMap<String, String>) -> Vec<RequestPart> {
    let Ok(envelope) = serde_json::from_str::<serde_json::Value>(raw) else {
        return vec![RequestPart::Text { text: raw.to_string() }];
    };

    let mut items = Vec::new();
    if let Some(prose) = envelope.get("content").and_then(serde_json::Value::as_str)
        && !prose.is_empty()
    {
        items.push(RequestPart::Text {
            text: prose.to_string(),
        });
    }

    if let Some(raw_calls) = envelope.get("tool_calls")
        && let Ok(calls) = serde_json::from_value::<Vec<ToolCall>>(raw_calls.clone())
    {
        for tc in calls {
            let thought_signature = decode_thought_signature(&tc.id);
            call_names.insert(tc.id, tc.name.clone());
            let args = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| serde_json::Value::String(tc.arguments));
            items.push(RequestPart::FunctionCall {
                function_call: RequestFunctionCall { name: tc.name, args },
                thought_signature,
            });
        }
    }

    if items.is_empty() {
        items.push(RequestPart::Text { text: raw.to_string() });
    }
    items
}

fn encode_tool_response_part(raw: &str, call_names: &HashMap<String, String>) -> RequestPart {
    let envelope = serde_json::from_str::<serde_json::Value>(raw)
        .unwrap_or_else(|_| serde_json::json!({ "content": raw, "tool_name": "tool" }));

    let fn_name = envelope
        .get("tool_name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            envelope
                .get("tool_call_id")
                .and_then(serde_json::Value::as_str)
                .and_then(|id| call_names.get(id))
                .cloned()
        })
        .unwrap_or_else(|| "tool".to_string());

    let extracted = envelope
        .get("content")
        .cloned()
        .map(|val| match val {
            serde_json::Value::String(s) => serde_json::from_str(&s).unwrap_or(serde_json::Value::String(s)),
            other => other,
        })
        .unwrap_or(envelope);

    let struct_payload = if extracted.is_object() {
        extracted
    } else {
        serde_json::json!({ "result": extracted })
    };

    RequestPart::FunctionResponse {
        function_response: FunctionResponse {
            name: fn_name,
            response: struct_payload,
        },
    }
}

pub(super) fn lower_gemini_tool_groups(
    dialect: ToolSchemaDialect,
    tools: Option<&[ToolSpec]>,
) -> anyhow::Result<Option<Vec<GeminiToolGroup>>> {
    let Some(specs) = tools else {
        return Ok(None);
    };
    let mut decls = Vec::with_capacity(specs.len());
    for spec in specs {
        let lowered = dialect.wire_schema(&spec.name, &spec.parameters).map_err(|err| {
            crate::providers::ProviderCapabilityError {
                provider: "gemini".to_string(),
                capability: "tool_schema_dialect".to_string(),
                message: err.to_string(),
            }
        })?;
        decls.push(GeminiFunctionDeclaration {
            name: spec.name.clone(),
            description: spec.description.clone(),
            parameters: lowered.into_owned(),
        });
    }
    if decls.is_empty() {
        Ok(None)
    } else {
        Ok(Some(vec![GeminiToolGroup {
            function_declarations: decls,
        }]))
    }
}

pub(super) fn decode_non_stream_response(wire: GenerateContentResponse) -> anyhow::Result<ChatResponse> {
    if let Some(api_err) = wire.error {
        anyhow::bail!("Gemini API error: {}", api_err.message);
    }

    let mut combined_text = String::new();
    let mut invocations = Vec::new();

    for cand in wire.candidates.unwrap_or_default() {
        for part in cand.content.parts {
            if let Some(segment) = part.text {
                combined_text.push_str(&segment);
            }
            if let Some(fc) = part.function_call {
                let Some(fn_name) = fc.name.filter(|s| !s.is_empty()) else {
                    continue;
                };
                let encoded_args = serde_json::to_string(&fc.args.unwrap_or_else(|| serde_json::json!({})))?;
                invocations.push(ToolCall {
                    id: encode_gemini_call_id(part.thought_signature.as_deref()),
                    name: fn_name,
                    arguments: encoded_args,
                });
            }
        }
    }

    if combined_text.is_empty() && invocations.is_empty() {
        anyhow::bail!("No response from Gemini");
    }

    Ok(ChatResponse {
        text: (!combined_text.is_empty()).then_some(combined_text),
        tool_calls: invocations,
        reasoning_content: None,
    })
}

pub(super) fn extract_gemini_usage(meta: Option<&serde_json::Value>) -> Option<TokenUsage> {
    let obj = meta?;
    let read_u32 = |key: &str| -> Option<u32> {
        obj.get(key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|val| u32::try_from(val).ok())
    };

    let prompt = read_u32("promptTokenCount");
    let completion = read_u32("candidatesTokenCount");
    let total = read_u32("totalTokenCount").or_else(|| prompt.zip(completion).map(|(p, c)| p.saturating_add(c)));
    let cached = read_u32("cachedContentTokenCount");
    let thoughts = read_u32("thoughtsTokenCount");

    if total.is_some() || (prompt.is_some() && completion.is_some()) {
        Some(TokenUsage::reported_with_cache(prompt, completion, total, None, cached).with_reasoning_tokens(thoughts))
    } else {
        None
    }
}

pub(super) fn fallback_char_usage(text: Option<&str>) -> TokenUsage {
    let char_len = text.map_or(0, |s| s.chars().count());
    ProviderUsageAccumulator::new().finish_or_estimate_completion_chars(char_len)
}
