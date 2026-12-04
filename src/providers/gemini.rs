//! Google Gemini provider with support for:
//! - Direct API key (from config or auth-profiles.json)
//! - Gemini CLI OAuth tokens (reuse existing ~/.gemini/ authentication)

use crate::llm::route_decision::{
    AttemptStatus, ProviderAttempt, ProviderUsageAccumulator, TokenUsage, sanitize_provider_response_id,
};
use crate::multimodal;
use crate::providers::traits::{
    ChatMessage, ChatResponse, ChatTrace, Provider, StreamChunk, StreamError, StreamOptions, StreamResult, ToolCall,
    ToolCallChunk, ToolCallChunkStatus, ToolsPayload,
};
use crate::providers::utf8_stream::SseTextDecoder;
use crate::tools::ToolSpec;
use async_trait::async_trait;
use futures::stream::{self, BoxStream, StreamExt};
use reqwest::Client;
use serde::{Deserialize, Serialize};
/// Provider name attached to byte-level UTF-8 decode failures on the
/// streaming path.
const STREAM_DECODER_LABEL: &str = "Gemini";

/// Gemini provider supporting multiple authentication methods.
pub struct GeminiProvider {
    auth: Option<GeminiAuth>,
}

/// Resolved credential — the variant determines both the HTTP auth method
/// and the diagnostic label returned by `auth_source()`.
#[derive(Debug)]
enum GeminiAuth {
    /// Explicit API key from config: sent as `?key=` query parameter.
    ExplicitKey(String),
    /// OAuth access token from Gemini CLI: sent as `Authorization: Bearer`.
    OAuthToken(String),
}

impl GeminiAuth {
    /// Whether this credential is an API key (sent as `?key=` query param).
    const fn is_api_key(&self) -> bool {
        matches!(self, Self::ExplicitKey(_))
    }

    /// Whether this credential is an OAuth token from Gemini CLI.
    const fn is_oauth(&self) -> bool {
        matches!(self, Self::OAuthToken(_))
    }

    /// The raw credential string.
    fn credential(&self) -> &str {
        match self {
            Self::ExplicitKey(s) | Self::OAuthToken(s) => s,
        }
    }
}

// ══════════════════════════════════════════════════════════════════════════════
// API REQUEST/RESPONSE TYPES
// ══════════════════════════════════════════════════════════════════════════════

#[derive(Debug, Serialize, Clone)]
struct GenerateContentRequest {
    contents: Vec<Content>,
    #[serde(rename = "systemInstruction", skip_serializing_if = "Option::is_none")]
    system_instruction: Option<Content>,
    #[serde(rename = "generationConfig")]
    generation_config: GenerationConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<GeminiToolGroup>>,
}

#[derive(Debug, Serialize, Clone)]
struct Content {
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    parts: Vec<RequestPart>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(untagged)]
enum RequestPart {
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
struct InlineData {
    mime_type: String,
    data: String,
}

#[derive(Debug, Serialize, Clone)]
struct RequestFunctionCall {
    name: String,
    args: serde_json::Value,
}

#[derive(Debug, Serialize, Clone)]
struct FunctionResponse {
    name: String,
    response: serde_json::Value,
}

#[derive(Debug, Serialize, Clone)]
struct GeminiToolGroup {
    #[serde(rename = "functionDeclarations")]
    function_declarations: Vec<GeminiFunctionDeclaration>,
}

#[derive(Debug, Serialize, Clone)]
struct GeminiFunctionDeclaration {
    name: String,
    description: String,
    parameters: serde_json::Value,
}

#[derive(Debug, Serialize, Clone)]
struct GenerationConfig {
    temperature: f64,
    #[serde(rename = "maxOutputTokens")]
    max_output_tokens: u32,
}

#[derive(Debug, Deserialize)]
struct GenerateContentResponse {
    #[serde(rename = "responseId", default)]
    response_id: Option<String>,
    candidates: Option<Vec<Candidate>>,
    error: Option<ApiError>,
    #[serde(rename = "usageMetadata", default)]
    usage_metadata: Option<serde_json::Value>,
    #[serde(default)]
    response: Option<Box<Self>>,
}

#[derive(Debug, Deserialize)]
struct Candidate {
    content: CandidateContent,
}

#[derive(Debug, Deserialize)]
struct CandidateContent {
    parts: Vec<ResponsePart>,
}

#[derive(Debug, Deserialize)]
struct ResponsePart {
    text: Option<String>,
    #[serde(rename = "thoughtSignature", default)]
    thought_signature: Option<String>,
    /// **S3 T3-2-C**: Gemini API surfaces tool invocations as
    /// `functionCall { name, args }` parts. `args` is the parsed JSON object
    /// (Gemini emits the full object at once; it does not stream argument
    /// fragments today). See [`FunctionCall`] for the wire shape.
    #[serde(rename = "functionCall", default)]
    function_call: Option<FunctionCall>,
}

/// Gemini API function call payload (used in both non-streaming responses and
/// `streamGenerateContent` chunks).
///
/// `args` is the structured JSON arguments object — Gemini emits it complete
/// in a single part rather than streaming fragments, so the streaming path
/// surfaces this as a `Completed` [`ToolCallChunk`].
#[derive(Debug, Deserialize)]
struct FunctionCall {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    args: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct ApiError {
    message: String,
}

impl GenerateContentResponse {
    /// cloudcode-pa wraps the actual response under `response`.
    fn into_effective_response(self) -> Self {
        match self {
            Self {
                response: Some(inner), ..
            } => *inner,
            other => other,
        }
    }
}

// ══════════════════════════════════════════════════════════════════════════════
// GEMINI CLI TOKEN STRUCTURES
// ══════════════════════════════════════════════════════════════════════════════

/// Public API endpoint for API key users.
const PUBLIC_API_ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta";

impl GeminiProvider {
    fn tool_call_id(thought_signature: Option<&str>) -> String {
        thought_signature.map_or_else(
            || uuid::Uuid::new_v4().to_string(),
            |signature| format!("gemini:{signature}:{}", uuid::Uuid::new_v4()),
        )
    }

    fn thought_signature_from_tool_call_id(id: &str) -> Option<String> {
        id.strip_prefix("gemini:")
            .and_then(|encoded| encoded.rsplit_once(':'))
            .map(|(signature, _)| signature.to_string())
            .filter(|signature| !signature.is_empty())
    }

    /// Create a new Gemini provider.
    ///
    /// Authentication priority:
    /// 1. Explicit API key passed in (from config or auth-profiles.json)
    /// 2. `GEMINI_API_KEY` env var (standard Google env)
    /// 3. `GOOGLE_API_KEY` env var (standard Google env)
    /// 4. Gemini CLI OAuth tokens (`~/.gemini/oauth_creds.json`)
    pub fn new(api_key: Option<&str>) -> Self {
        let resolved_auth = api_key
            .and_then(Self::normalize_non_empty)
            .map(GeminiAuth::ExplicitKey)
            .or_else(Self::try_env_var_key)
            .or_else(|| Self::try_load_gemini_cli_token().map(GeminiAuth::OAuthToken));

        Self { auth: resolved_auth }
    }

    /// Try standard Google API env vars: `GEMINI_API_KEY`, then `GOOGLE_API_KEY`.
    fn try_env_var_key() -> Option<GeminiAuth> {
        std::env::var("GEMINI_API_KEY")
            .ok()
            .and_then(|v| Self::normalize_non_empty(&v))
            .or_else(|| {
                std::env::var("GOOGLE_API_KEY")
                    .ok()
                    .and_then(|v| Self::normalize_non_empty(&v))
            })
            .map(GeminiAuth::ExplicitKey)
    }

    fn normalize_non_empty(value: &str) -> Option<String> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    /// Gemini CLI OAuth (`~/.gemini/oauth_creds.json`) is not loaded.
    const fn try_load_gemini_cli_token() -> Option<String> {
        None
    }

    /// Check if Gemini CLI is configured and has valid credentials
    pub const fn has_cli_credentials() -> bool {
        false
    }

    /// Check if any Gemini authentication is available (env vars or file-based).
    pub fn has_any_auth() -> bool {
        Self::try_env_var_key().is_some() || Self::has_cli_credentials()
    }

    /// Get authentication source description for diagnostics.
    pub const fn auth_source(&self) -> &'static str {
        match self.auth.as_ref() {
            Some(GeminiAuth::ExplicitKey(_)) => "config/env",
            Some(GeminiAuth::OAuthToken(_)) => "Gemini CLI OAuth",
            None => "none",
        }
    }

    fn format_model_name(model: &str) -> String {
        if model.starts_with("models/") {
            model.to_string()
        } else {
            format!("models/{model}")
        }
    }

    fn format_internal_model_name(model: &str) -> String {
        model.strip_prefix("models/").unwrap_or(model).to_string()
    }

    /// Build the API URL based on auth type.
    ///
    /// - API key users → public `generativelanguage.googleapis.com/v1beta`
    /// - OAuth users → internal `cloudcode-pa.googleapis.com/v1internal`
    ///
    /// The Gemini CLI OAuth tokens are scoped for the internal Code Assist API,
    /// not the public API. Sending them to the public endpoint results in
    /// "400 Bad Request: API key not valid" errors.
    /// See: https://github.com/google-gemini/gemini-cli/issues/19200
    fn build_generate_content_url(model: &str, auth: &GeminiAuth) -> anyhow::Result<String> {
        if auth.is_oauth() {
            anyhow::bail!("{}", crate::auth::terms::GEMINI_CLI_OAUTH_REMOVED);
        }
        let model_name = Self::format_model_name(model);
        let base_url = format!("{PUBLIC_API_ENDPOINT}/{model_name}:generateContent");
        if auth.is_api_key() {
            Ok(format!("{base_url}?key={}", auth.credential()))
        } else {
            Ok(base_url)
        }
    }

    /// **S3 T3-2-C**: Build the streaming URL using `streamGenerateContent`.
    ///
    /// We pass `?alt=sse` so Gemini emits standard `data: {...}\n\n` SSE
    /// records rather than a streamed JSON array; the SSE shape is much
    /// easier to parse incrementally and matches the OpenAI / Anthropic
    /// parsing approach already used in this crate.
    fn build_stream_url(model: &str, auth: &GeminiAuth) -> anyhow::Result<String> {
        if auth.is_oauth() {
            anyhow::bail!("{}", crate::auth::terms::GEMINI_CLI_OAUTH_REMOVED);
        }
        let model_name = Self::format_model_name(model);
        let base = format!("{PUBLIC_API_ENDPOINT}/{model_name}:streamGenerateContent");
        if auth.is_api_key() {
            Ok(format!("{base}?alt=sse&key={}", auth.credential()))
        } else {
            Ok(format!("{base}?alt=sse"))
        }
    }

    fn http_client(&self) -> Client {
        crate::config::build_runtime_proxy_client_with_connect_timeout("provider.gemini", 10)
            .map_err(|e| {
                tracing::error!("proxy build failed for provider.gemini, using direct: {e}");
                e
            })
            .unwrap_or_else(|_| crate::prx_http_client())
    }

    fn build_generate_content_request(
        &self,
        auth: &GeminiAuth,
        url: &str,
        request: &GenerateContentRequest,
        model: &str,
    ) -> anyhow::Result<reqwest::RequestBuilder> {
        if auth.is_oauth() {
            anyhow::bail!("{}", crate::auth::terms::GEMINI_CLI_OAUTH_REMOVED);
        }
        let parameter_model = model.strip_prefix("models/").unwrap_or(model);
        Ok(self.http_client().post(url).json(
            &super::parameter_wire::request(
                "gemini",
                super::parameter_wire::Format::Gemini,
                parameter_model,
                request,
            )
            .with_default_output_limit(),
        ))
    }
}

impl GeminiProvider {
    /// Convert generic `ChatMessage` history into Gemini-native `Content`
    /// values plus an optional combined `systemInstruction`. Used by both
    /// non-streaming `chat_with_history` and `stream_chat_with_history`.
    fn convert_messages(messages: &[ChatMessage]) -> (Option<Content>, Vec<Content>) {
        let mut system_parts: Vec<&str> = Vec::new();
        let mut contents: Vec<Content> = Vec::new();
        let mut tool_name_by_id = std::collections::HashMap::<String, String>::new();

        for msg in messages {
            match msg.role.as_str() {
                "system" => system_parts.push(&msg.content),
                "user" => contents.push(Content {
                    role: Some("user".to_string()),
                    parts: Self::convert_user_parts(&msg.content),
                }),
                "assistant" => {
                    let parts = Self::convert_assistant_parts(&msg.content, &mut tool_name_by_id);
                    contents.push(Content {
                        // Gemini API uses "model" role instead of "assistant".
                        role: Some("model".to_string()),
                        parts,
                    });
                }
                "tool" => {
                    let part = Self::convert_tool_result_part(&msg.content, &tool_name_by_id);
                    contents.push(Content {
                        // Gemini function responses are sent as user turns.
                        role: Some("user".to_string()),
                        parts: vec![part],
                    });
                }
                _ => {}
            }
        }

        let system_instruction = if system_parts.is_empty() {
            None
        } else {
            Some(Content {
                role: None,
                parts: vec![RequestPart::Text {
                    text: system_parts.join("\n\n"),
                }],
            })
        };

        (system_instruction, contents)
    }

    fn convert_user_parts(content: &str) -> Vec<RequestPart> {
        let (cleaned, image_refs) = multimodal::parse_image_markers(content);
        if image_refs.is_empty() {
            return vec![RequestPart::Text {
                text: content.to_string(),
            }];
        }

        let mut parts = Vec::new();
        if !cleaned.trim().is_empty() {
            parts.push(RequestPart::Text {
                text: cleaned.trim().to_string(),
            });
        }
        for image_ref in image_refs {
            let Some(payload) = image_ref.strip_prefix("data:") else {
                parts.push(RequestPart::Text {
                    text: format!("[IMAGE:{image_ref}]"),
                });
                continue;
            };
            let Some((mime_type, data)) = payload.split_once(";base64,") else {
                parts.push(RequestPart::Text {
                    text: format!("[IMAGE:{image_ref}]"),
                });
                continue;
            };
            parts.push(RequestPart::InlineData {
                inline_data: InlineData {
                    mime_type: mime_type.to_string(),
                    data: data
                        .chars()
                        .filter(|character| !character.is_ascii_whitespace())
                        .collect(),
                },
            });
        }

        if parts.is_empty() {
            vec![RequestPart::Text {
                text: content.to_string(),
            }]
        } else {
            parts
        }
    }

    fn convert_assistant_parts(
        content: &str,
        tool_name_by_id: &mut std::collections::HashMap<String, String>,
    ) -> Vec<RequestPart> {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(content) else {
            return vec![RequestPart::Text {
                text: content.to_string(),
            }];
        };
        let mut parts = Vec::new();
        if let Some(text) = value.get("content").and_then(serde_json::Value::as_str) {
            if !text.is_empty() {
                parts.push(RequestPart::Text { text: text.to_string() });
            }
        }
        if let Some(tool_calls) = value.get("tool_calls") {
            if let Ok(tool_calls) = serde_json::from_value::<Vec<ToolCall>>(tool_calls.clone()) {
                for call in tool_calls {
                    let thought_signature = Self::thought_signature_from_tool_call_id(&call.id);
                    tool_name_by_id.insert(call.id, call.name.clone());
                    let args = serde_json::from_str(&call.arguments)
                        .unwrap_or_else(|_| serde_json::Value::String(call.arguments));
                    parts.push(RequestPart::FunctionCall {
                        function_call: RequestFunctionCall { name: call.name, args },
                        thought_signature,
                    });
                }
            }
        }
        if parts.is_empty() {
            parts.push(RequestPart::Text {
                text: content.to_string(),
            });
        }
        parts
    }

    fn convert_tool_result_part(
        content: &str,
        tool_name_by_id: &std::collections::HashMap<String, String>,
    ) -> RequestPart {
        let parsed = serde_json::from_str::<serde_json::Value>(content).unwrap_or_else(|_| {
            serde_json::json!({
                "content": content,
                "tool_name": "tool"
            })
        });
        let name = parsed
            .get("tool_name")
            .and_then(serde_json::Value::as_str)
            .map(ToString::to_string)
            .or_else(|| {
                parsed
                    .get("tool_call_id")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|id| tool_name_by_id.get(id))
                    .cloned()
            })
            .unwrap_or_else(|| "tool".to_string());
        let response = parsed
            .get("content")
            .cloned()
            .map(|value| match value {
                serde_json::Value::String(text) => {
                    serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))
                }
                other => other,
            })
            .unwrap_or(parsed);
        // Gemini declares FunctionResponse.response as a protobuf Struct, so
        // scalar/array tool outputs must be wrapped in an object.
        let response = if response.is_object() {
            response
        } else {
            serde_json::json!({ "result": response })
        };
        RequestPart::FunctionResponse {
            function_response: FunctionResponse { name, response },
        }
    }

    /// Lower every published tool schema to what this endpoint was declared to
    /// accept, or refuse the request naming the tool that cannot be offered.
    fn native_tools(&self, tools: Option<&[ToolSpec]>) -> anyhow::Result<Option<Vec<GeminiToolGroup>>> {
        let Some(items) = tools else {
            return Ok(None);
        };
        let dialect = self.tool_schema_dialect();
        let mut declarations = Vec::with_capacity(items.len());
        for tool in items {
            let parameters =
                dialect
                    .wire_schema(&tool.name, &tool.parameters)
                    .map_err(|error| super::ProviderCapabilityError {
                        provider: "gemini".to_string(),
                        capability: "tool_schema_dialect".to_string(),
                        message: error.to_string(),
                    })?;
            declarations.push(GeminiFunctionDeclaration {
                name: tool.name.clone(),
                description: tool.description.clone(),
                parameters: parameters.into_owned(),
            });
        }
        Ok((!declarations.is_empty()).then_some(vec![GeminiToolGroup {
            function_declarations: declarations,
        }]))
    }

    fn parse_response(result: GenerateContentResponse) -> anyhow::Result<ChatResponse> {
        if let Some(err) = result.error {
            anyhow::bail!("Gemini API error: {}", err.message);
        }
        let mut text = String::new();
        let mut tool_calls = Vec::new();
        for candidate in result.candidates.unwrap_or_default() {
            for part in candidate.content.parts {
                if let Some(delta) = part.text {
                    text.push_str(&delta);
                }
                if let Some(call) = part.function_call {
                    let Some(name) = call.name.filter(|name| !name.is_empty()) else {
                        continue;
                    };
                    tool_calls.push(ToolCall {
                        id: Self::tool_call_id(part.thought_signature.as_deref()),
                        name,
                        arguments: serde_json::to_string(&call.args.unwrap_or_else(|| serde_json::json!({})))?,
                    });
                }
            }
        }
        if text.is_empty() && tool_calls.is_empty() {
            anyhow::bail!("No response from Gemini");
        }
        Ok(ChatResponse {
            text: (!text.is_empty()).then_some(text),
            tool_calls,
            reasoning_content: None,
        })
    }

    fn usage_metadata_to_reported(metadata: Option<&serde_json::Value>) -> Option<TokenUsage> {
        let metadata = metadata?;
        let field = |name: &str| -> Option<u32> {
            metadata
                .get(name)
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
        };
        let prompt = field("promptTokenCount");
        let completion = field("candidatesTokenCount");
        let total = field("totalTokenCount").or_else(|| prompt.zip(completion).map(|(p, c)| p.saturating_add(c)));
        let cache_read = field("cachedContentTokenCount");
        let reasoning = field("thoughtsTokenCount");

        if total.is_some() || prompt.zip(completion).is_some() {
            Some(
                TokenUsage::reported_with_cache(prompt, completion, total, None, cache_read)
                    .with_reasoning_tokens(reasoning),
            )
        } else {
            None
        }
    }

    fn estimate_completion_usage(text: &str) -> TokenUsage {
        let accumulator = ProviderUsageAccumulator::new();
        accumulator.finish_or_estimate_completion_chars(text.chars().count())
    }

    async fn send_generate_content_metered(
        &self,
        contents: Vec<Content>,
        system_instruction: Option<Content>,
        model: &str,
        temperature: f64,
        tools: Option<&[ToolSpec]>,
    ) -> anyhow::Result<(ChatResponse, TokenUsage, Option<String>)> {
        let auth = self.auth.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "Gemini API key not found. Options:\n\
                 1. Add api_key to your Gemini provider config\n\
                 2. Set GEMINI_API_KEY or GOOGLE_API_KEY env var\n\
                 3. Get an API key from https://aistudio.google.com/app/apikey\n\
                 4. Run `prx init` to configure"
            )
        })?;

        let request = GenerateContentRequest {
            contents,
            system_instruction,
            generation_config: GenerationConfig {
                temperature,
                max_output_tokens: 8192,
            },
            tools: self.native_tools(tools)?,
        };

        let url = Self::build_generate_content_url(model, auth)?;

        let response = self
            .build_generate_content_request(auth, &url, &request, model)?
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        if !response.status().is_success() {
            let status = response.status();
            let error_text = super::read_error_body(response).await;
            anyhow::bail!("Gemini API error ({status}): {error_text}");
        }

        let header_response_id = super::traits::response_id_from_headers(response.headers());
        let result: GenerateContentResponse = response.json().await?;
        let outer_response_id = result.response_id.clone();
        let result = result.into_effective_response();
        let response_id = result
            .response_id
            .as_deref()
            .or(outer_response_id.as_deref())
            .and_then(sanitize_provider_response_id)
            .or(header_response_id);
        let usage = Self::usage_metadata_to_reported(result.usage_metadata.as_ref());
        let parsed = Self::parse_response(result)?;
        let tokens_used =
            usage.unwrap_or_else(|| Self::estimate_completion_usage(parsed.text.as_deref().unwrap_or("")));
        Ok((parsed, tokens_used, response_id))
    }

    async fn send_generate_content(
        &self,
        contents: Vec<Content>,
        system_instruction: Option<Content>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        self.send_generate_content_metered(contents, system_instruction, model, temperature, None)
            .await?
            .0
            .text
            .ok_or_else(|| anyhow::anyhow!("Gemini returned tool calls where text was required"))
    }
}

// ══════════════════════════════════════════════════════════════════════════════
// STREAMING (S3 T3-2-C)
// ══════════════════════════════════════════════════════════════════════════════
//
// Gemini's `:streamGenerateContent` returns either:
//   - a JSON array streamed incrementally (the default), or
//   - standard SSE (`data: {json}\n\n`) when called with `?alt=sse`.
//
// We use `?alt=sse` to match the framing already handled by Anthropic /
// OpenAI parsers and avoid building an ad-hoc JSON-array-stream parser.
//
// Each SSE event payload is a fully-typed `GenerateContentResponse` with one
// or more `candidates[].content.parts[]`. Parts may carry:
//   - `text` deltas (we emit `StreamChunk::delta`), or
//   - a `functionCall { name, args }` object (we emit one terminal
//     `ToolCallChunk { status: Completed, args: <serialized JSON>, .. }`).
//
// **Gemini specifics**: Gemini does NOT stream function-call argument
// fragments today — the `args` object arrives complete in a single part.
// We therefore use the legacy "completion protocol" (single `Completed`
// chunk) for tool calls, mirroring the current Anthropic / OpenAI emission
// shape pre-T3-2. If/when Google adds incremental function-call streaming
// we can upgrade to the dual-phase `Streaming` + `Completed` protocol
// defined in T3-0.

/// Parse a single Gemini SSE record (`data: {...}` lines plus an optional
/// blank-line terminator). Returns `Ok(None)` for empty / comment-only
/// records, `Ok(Some(resp))` for a successfully decoded payload, and
/// `Err(StreamError::InvalidSse)` if the `data:` line is not valid JSON.
fn parse_gemini_sse_record(record: &str) -> StreamResult<Option<GenerateContentResponse>> {
    let mut data_lines: Vec<&str> = Vec::new();
    for line in record.split('\n') {
        let line = line.trim_end_matches('\r');
        // SSE comments start with ":" and must be ignored.
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start());
        }
        // Other SSE fields (`event:`, `id:`, `retry:`) are not used by Gemini.
    }
    if data_lines.is_empty() {
        return Ok(None);
    }
    let payload = data_lines.join("\n");
    if payload == "[DONE]" {
        // Gemini does not actually emit `[DONE]` today, but be defensive.
        return Ok(None);
    }
    let parsed: GenerateContentResponse =
        serde_json::from_str(&payload).map_err(|e| StreamError::InvalidSse(format!("gemini SSE json: {e}")))?;
    Ok(Some(parsed))
}

/// Drain one `GenerateContentResponse` chunk into zero or more `StreamChunk`
/// values, threading the running `tool_call_order` counter so successive
/// function-call chunks get monotonically increasing `index`es.
///
/// Returns `Err(StreamError::Provider)` if the chunk carries an API-level
/// error (`error.message` populated).
fn drain_gemini_chunk(
    chunk: GenerateContentResponse,
    tool_call_order: &mut usize,
    count_tokens: bool,
) -> StreamResult<Vec<StreamChunk>> {
    let effective = chunk.into_effective_response();
    if let Some(err) = effective.error {
        // Prefixed like every other upstream error, so an upstream message can
        // never read as one of PRX's own (a tool-schema refusal starts the
        // message; D-069 L-2).
        return Err(StreamError::Provider(format!(
            "Gemini stream error: {}",
            super::sanitize_api_error(&err.message)
        )));
    }
    let usage = GeminiProvider::usage_metadata_to_reported(effective.usage_metadata.as_ref());
    let mut out: Vec<StreamChunk> = Vec::new();
    if let Some(candidates) = effective.candidates {
        for candidate in candidates {
            for part in candidate.content.parts {
                if let Some(text) = part.text {
                    if !text.is_empty() {
                        let mut sc = StreamChunk::delta(text);
                        if count_tokens {
                            sc = sc.with_token_estimate();
                        }
                        out.push(sc);
                    }
                }
                if let Some(call) = part.function_call {
                    let name = call.name.unwrap_or_default();
                    if name.is_empty() {
                        // Defensive: skip malformed function_call entries that
                        // are missing a name — surfacing them would break the
                        // driver's tool dispatch which keys on the registered
                        // tool name.
                        continue;
                    }
                    // `serde_json::to_string` on a parsed `Value` cannot
                    // realistically fail (no non-string map keys, no NaN at this
                    // layer); fall back to `{}` defensively so a malformed
                    // payload degrades gracefully rather than killing the
                    // streaming task mid-tool-call.
                    let args_str = call.args.map_or_else(
                        || "{}".to_string(),
                        |v| serde_json::to_string(&v).unwrap_or_else(|_| "{}".to_string()),
                    );
                    // Gemini does not provide stable tool-call IDs in its API
                    // surface (function calls are correlated by name + position).
                    // Generate a UUID to align with OpenAI / Anthropic semantics
                    // expected by the driver-side aggregator.
                    let id = GeminiProvider::tool_call_id(part.thought_signature.as_deref());
                    let index = *tool_call_order;
                    *tool_call_order = tool_call_order.saturating_add(1);
                    let tc = ToolCallChunk {
                        id,
                        name,
                        args: args_str,
                        index,
                        arguments_delta: None,
                        status: ToolCallChunkStatus::Completed,
                    };
                    out.push(StreamChunk::tool_call_chunk(vec![tc]));
                }
            }
        }
    }
    if let Some(usage) = usage {
        out.push(StreamChunk::usage(usage));
    }
    Ok(out)
}

#[async_trait]
impl Provider for GeminiProvider {
    /// Gemini's API rejects `additionalProperties`, `minLength`, `minimum` and
    /// the rest of [`crate::tools::schema::GEMINI_UNSUPPORTED_KEYWORDS`], so
    /// every tool schema goes out through `SchemaCleanr::clean_for_gemini`
    /// (here and in `chat_with_history`). The model therefore never sees those
    /// constraints and must not be held to them on the way back.
    fn tool_schema_dialect(&self) -> crate::tools::ToolSchemaDialect {
        crate::tools::ToolSchemaDialect::Gemini
    }

    fn capabilities(&self) -> crate::providers::traits::ProviderCapabilities {
        crate::providers::traits::ProviderCapabilities {
            native_tool_calling: true,
            vision: true,
        }
    }

    fn convert_tools(&self, tools: &[ToolSpec]) -> anyhow::Result<ToolsPayload> {
        let dialect = self.tool_schema_dialect();
        let mut function_declarations = Vec::with_capacity(tools.len());
        for tool in tools {
            let parameters =
                dialect
                    .wire_schema(&tool.name, &tool.parameters)
                    .map_err(|error| super::ProviderCapabilityError {
                        provider: "gemini".to_string(),
                        capability: "tool_schema_dialect".to_string(),
                        message: error.to_string(),
                    })?;
            function_declarations.push(serde_json::json!({
                "name": tool.name,
                "description": tool.description,
                "parameters": parameters,
            }));
        }
        Ok(ToolsPayload::Gemini { function_declarations })
    }

    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let system_instruction = system_prompt.map(|sys| Content {
            role: None,
            parts: vec![RequestPart::Text { text: sys.to_string() }],
        });

        let contents = vec![Content {
            role: Some("user".to_string()),
            parts: vec![RequestPart::Text {
                text: message.to_string(),
            }],
        }];

        self.send_generate_content(contents, system_instruction, model, temperature)
            .await
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let (system_instruction, contents) = Self::convert_messages(messages);
        self.send_generate_content(contents, system_instruction, model, temperature)
            .await
    }

    async fn chat(
        &self,
        request: crate::providers::traits::ChatRequest<'_>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<ChatResponse> {
        Ok(self.chat_traced(request, model, temperature).await?.response)
    }

    async fn chat_traced(
        &self,
        request: crate::providers::traits::ChatRequest<'_>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<ChatTrace> {
        let started_at = chrono::Utc::now();
        let (system_instruction, contents) = Self::convert_messages(request.messages);
        let (response, tokens_used, provider_response_id) = self
            .send_generate_content_metered(contents, system_instruction, model, temperature, request.tools)
            .await?;
        let finished_at = chrono::Utc::now();
        Ok(ChatTrace {
            response,
            attempts: vec![ProviderAttempt {
                seq: 1,
                provider: "gemini".to_string(),
                model: model.to_string(),
                started_at,
                finished_at,
                status: AttemptStatus::Success,
                error_class: None,
                error_message: None,
                provider_response_id,
            }],
            final_provider: "gemini".to_string(),
            final_model: model.to_string(),
            served_member: None,
            tokens_used,
        })
    }

    async fn chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[serde_json::Value],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<ChatResponse> {
        let tool_specs = tools
            .iter()
            .map(|tool| {
                let function = tool
                    .get("function")
                    .ok_or_else(|| anyhow::anyhow!("Gemini tool definition is missing 'function'"))?;
                let name = function
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| anyhow::anyhow!("Gemini tool definition is missing function.name"))?;
                Ok(ToolSpec {
                    name: name.to_string(),
                    description: function
                        .get("description")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    parameters: function
                        .get("parameters")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({"type": "object"})),
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let (system_instruction, contents) = Self::convert_messages(messages);
        Ok(self
            .send_generate_content_metered(contents, system_instruction, model, temperature, Some(&tool_specs))
            .await?
            .0)
    }

    async fn warmup(&self) -> anyhow::Result<()> {
        if let Some(auth) = self.auth.as_ref() {
            // cloudcode-pa does not expose a lightweight model-list probe like the public API.
            // Avoid false negatives for valid Gemini CLI OAuth credentials.
            if auth.is_oauth() {
                anyhow::bail!("{}", crate::auth::terms::GEMINI_CLI_OAUTH_REMOVED);
            }

            let url = if auth.is_api_key() {
                format!(
                    "https://generativelanguage.googleapis.com/v1beta/models?key={}",
                    auth.credential()
                )
            } else {
                "https://generativelanguage.googleapis.com/v1beta/models".to_string()
            };

            self.http_client()
                .get(&url)
                .send()
                .await
                .map_err(reqwest::Error::without_url)?
                .error_for_status()
                .map_err(reqwest::Error::without_url)?;
        }
        Ok(())
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    /// **S3 T3-2-C**: Native Gemini `:streamGenerateContent` (SSE mode).
    ///
    /// Each `data:` record decodes to a partial [`GenerateContentResponse`];
    /// text parts are emitted as [`StreamChunk::delta`] and any `functionCall`
    /// part is emitted as a single terminal `Completed` [`ToolCallChunk`]
    /// (Gemini does not stream function-call argument fragments today —
    /// see TODO at the top of the streaming section).
    fn stream_chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
        options: StreamOptions,
    ) -> BoxStream<'static, StreamResult<StreamChunk>> {
        let Some(auth) = self.auth.as_ref() else {
            return stream::once(async {
                Err(StreamError::Provider(
                    "Gemini API key not found — set GEMINI_API_KEY or GOOGLE_API_KEY".into(),
                ))
            })
            .boxed();
        };
        if auth.is_oauth() {
            let message = crate::auth::terms::GEMINI_CLI_OAUTH_REMOVED.to_string();
            return stream::once(async move { Err(StreamError::Provider(message)) }).boxed();
        }

        let (system_instruction, contents) = Self::convert_messages(messages);
        // Lowered before the connection is opened, so a tool this endpoint
        // cannot be offered ends the turn with the reason, not an upstream 400.
        let tools = match self.native_tools(options.tools.as_deref()) {
            Ok(tools) => tools,
            Err(error) => {
                let message = error.to_string();
                return stream::once(async move { Err(StreamError::Provider(message)) }).boxed();
            }
        };
        let request_body = GenerateContentRequest {
            contents,
            system_instruction,
            generation_config: GenerationConfig {
                temperature,
                max_output_tokens: 8192,
            },
            tools,
        };

        let url = match Self::build_stream_url(model, auth) {
            Ok(url) => url,
            Err(error) => {
                let message = error.to_string();
                return stream::once(async move { Err(StreamError::Provider(message)) }).boxed();
            }
        };
        let client = self.http_client();
        let model_owned = Self::format_internal_model_name(model);
        let count_tokens = options.count_tokens;

        let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(64);

        super::parameter_capture::spawn(async move {
            let request_builder = client.post(&url).header("accept", "text/event-stream").json(
                &super::parameter_wire::request(
                    "gemini",
                    super::parameter_wire::Format::Gemini,
                    &model_owned,
                    &request_body,
                )
                .with_default_output_limit(),
            );

            let response = match super::liveness::CallStart::now()
                .send(STREAM_DECODER_LABEL, request_builder)
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    return;
                }
            };

            if !response.status().is_success() {
                let _ = tx.send(Err(super::stream_api_error("Gemini", response).await)).await;
                return;
            }

            let header_response_id = super::traits::response_id_from_headers(response.headers());
            let mut stream_response_id: Option<String> = None;
            let mut tool_call_order: usize = 0;
            let mut byte_stream = super::liveness::watch(response, STREAM_DECODER_LABEL, super::liveness::Framing::Sse);
            let mut buf = String::new();
            // Byte-level decoder; `buf` above stays the SSE record accumulator.
            let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);

            // Stop reading as soon as nobody consumes the stream.
            'outer: while let Some(bytes_res) = tokio::select! {
                () = tx.closed() => return,
                next = byte_stream.next() => next,
            } {
                let bytes = match bytes_res {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                };
                // A character split across chunk boundaries is carried over,
                // not treated as corruption.
                if let Err(e) = decoder.push(&bytes, &mut buf) {
                    let _ = tx.send(Err(e)).await;
                    return;
                }

                // SSE records are separated by blank lines (`\n\n`).
                while let Some(end) = buf.find("\n\n") {
                    let record: String = buf.drain(..end + 2).collect();
                    let parsed = match parse_gemini_sse_record(&record) {
                        Ok(Some(p)) => p,
                        Ok(None) => continue,
                        Err(e) => {
                            let _ = tx.send(Err(e)).await;
                            return;
                        }
                    };
                    if stream_response_id.is_none() {
                        stream_response_id = parsed
                            .response
                            .as_deref()
                            .and_then(|inner| inner.response_id.as_deref())
                            .or(parsed.response_id.as_deref())
                            .and_then(sanitize_provider_response_id);
                    }
                    let chunks = match drain_gemini_chunk(parsed, &mut tool_call_order, count_tokens) {
                        Ok(cs) => cs,
                        Err(e) => {
                            let _ = tx.send(Err(e)).await;
                            return;
                        }
                    };
                    for chunk in chunks {
                        if tx.send(Ok(chunk)).await.is_err() {
                            break 'outer;
                        }
                    }
                }
            }

            // A character left half-decoded when the body ended is real truncation.
            if let Err(e) = decoder.finish() {
                let _ = tx.send(Err(e)).await;
                return;
            }

            // Gemini's SSE stream simply closes when complete (no
            // explicit `[DONE]` marker), so we always emit a synthesised
            // final chunk after the byte stream is drained.
            let _ = tx
                .send(Ok(
                    StreamChunk::final_chunk().with_provider_response_id(stream_response_id.or(header_response_id))
                ))
                .await;
        });

        stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|chunk| (chunk, rx)) }).boxed()
    }
}

#[allow(clippy::indexing_slicing)]
#[cfg(test)]
mod tests;
