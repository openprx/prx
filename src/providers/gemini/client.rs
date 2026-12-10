//! `GeminiProvider` methods and `Provider` trait implementation.

use super::stream::{STREAM_DECODER_LABEL, pump_gemini_sse_response};
use super::wire::{
    Content, GEMINI_DEFAULT_MAX_OUTPUT_TOKENS, GeminiAuth, GeminiProvider, GeminiToolGroup, GenerateContentRequest,
    GenerateContentResponse, GenerationConfig, RequestPart, decode_non_stream_response, encode_user_message_parts,
    extract_gemini_usage, fallback_char_usage, lower_gemini_tool_groups, map_gemini_history,
};
use crate::llm::route_decision::{AttemptStatus, ProviderAttempt, TokenUsage, sanitize_provider_response_id};
use crate::providers::traits::{
    ChatMessage, ChatRequest, ChatResponse, ChatTrace, Provider, ProviderCapabilities, StreamChunk, StreamError,
    StreamOptions, StreamResult, ToolsPayload, response_id_from_headers,
};
use crate::tools::{ToolSchemaDialect, ToolSpec};
use async_trait::async_trait;
use futures_util::stream::{self as futures_stream, BoxStream, StreamExt};
use reqwest::Client;

impl GeminiProvider {
    /// Construct a Gemini adapter from an explicit credential or standard environment variables.
    pub fn new(explicit_key: Option<&str>) -> Self {
        let resolved = explicit_key
            .and_then(Self::normalize_non_empty)
            .map(GeminiAuth::ExplicitKey)
            .or_else(Self::env_api_key)
            .or_else(|| Self::retired_cli_oauth_token().map(GeminiAuth::OAuthToken));
        Self { auth: resolved }
    }

    fn env_api_key() -> Option<GeminiAuth> {
        std::env::var("GEMINI_API_KEY")
            .ok()
            .and_then(|val| Self::normalize_non_empty(&val))
            .or_else(|| {
                std::env::var("GOOGLE_API_KEY")
                    .ok()
                    .and_then(|val| Self::normalize_non_empty(&val))
            })
            .map(GeminiAuth::ExplicitKey)
    }

    pub(super) fn normalize_non_empty(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    const fn retired_cli_oauth_token() -> Option<String> {
        None
    }

    /// Gemini CLI local OAuth reuse is disabled by policy.
    pub const fn has_cli_credentials() -> bool {
        false
    }

    /// Whether an ambient environment credential is available for Gemini.
    pub fn has_any_auth() -> bool {
        Self::env_api_key().is_some() || Self::has_cli_credentials()
    }

    /// Human-readable credential origin label for diagnostics.
    pub const fn auth_source(&self) -> &'static str {
        match self.auth.as_ref() {
            Some(GeminiAuth::ExplicitKey(_)) => "config/env",
            Some(GeminiAuth::OAuthToken(_)) => "Gemini CLI OAuth",
            None => "none",
        }
    }

    #[cfg(test)]
    pub(super) fn format_model_name(model_id: &str) -> String {
        super::qualify_gemini_model_path(model_id)
    }

    pub(super) fn format_internal_model_name(model_id: &str) -> String {
        model_id.strip_prefix("models/").unwrap_or(model_id).to_string()
    }

    pub(super) fn build_generate_content_url(model_id: &str, auth: &GeminiAuth) -> anyhow::Result<String> {
        super::build_generate_content_url(model_id, auth)
    }

    pub(super) fn build_stream_url(model_id: &str, auth: &GeminiAuth) -> anyhow::Result<String> {
        super::build_stream_url(model_id, auth)
    }

    pub(super) fn build_http_client(&self) -> Client {
        match crate::config::build_runtime_proxy_client_with_connect_timeout("provider.gemini", 10) {
            Ok(client) => client,
            Err(err) => {
                tracing::error!("proxy client setup failed for provider.gemini, falling back to direct client: {err}");
                crate::prx_http_client()
            }
        }
    }

    pub(super) fn build_generate_content_request(
        &self,
        auth: &GeminiAuth,
        endpoint_url: &str,
        payload: &GenerateContentRequest,
        model_id: &str,
    ) -> anyhow::Result<reqwest::RequestBuilder> {
        if auth.is_retired_cli_oauth() {
            anyhow::bail!("{}", crate::auth::terms::GEMINI_CLI_OAUTH_REMOVED);
        }
        let clean_model = Self::format_internal_model_name(model_id);
        let parameterized = crate::providers::parameter_wire::request(
            "gemini",
            crate::providers::parameter_wire::Format::Gemini,
            &clean_model,
            payload,
        )
        .with_default_output_limit();
        Ok(self.build_http_client().post(endpoint_url).json(&parameterized))
    }

    pub(super) fn convert_messages(messages: &[ChatMessage]) -> (Option<Content>, Vec<Content>) {
        map_gemini_history(messages)
    }

    #[cfg(test)]
    pub(super) fn convert_user_parts(raw: &str) -> Vec<RequestPart> {
        encode_user_message_parts(raw)
    }

    pub(super) fn native_tools(&self, tools: Option<&[ToolSpec]>) -> anyhow::Result<Option<Vec<GeminiToolGroup>>> {
        lower_gemini_tool_groups(self.tool_schema_dialect(), tools)
    }

    #[cfg(test)]
    pub(super) fn parse_response(wire: GenerateContentResponse) -> anyhow::Result<ChatResponse> {
        decode_non_stream_response(wire)
    }

    #[cfg(test)]
    pub(super) fn usage_metadata_to_reported(meta: Option<&serde_json::Value>) -> Option<TokenUsage> {
        extract_gemini_usage(meta)
    }

    async fn execute_metered_generation(
        &self,
        turns: Vec<Content>,
        sys_instruction: Option<Content>,
        model_id: &str,
        temperature: f64,
        tools: Option<&[ToolSpec]>,
    ) -> anyhow::Result<(ChatResponse, TokenUsage, Option<String>)> {
        let lowered_tools = self.native_tools(tools)?;
        let auth = self.auth.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "Gemini API key not found. Configure `api_key` on provider \"gemini\", \
                 export GEMINI_API_KEY / GOOGLE_API_KEY, or run `prx init`."
            )
        })?;

        let req_body = GenerateContentRequest {
            contents: turns,
            system_instruction: sys_instruction,
            generation_config: GenerationConfig {
                temperature,
                max_output_tokens: GEMINI_DEFAULT_MAX_OUTPUT_TOKENS,
            },
            tools: lowered_tools,
        };

        let target_url = Self::build_generate_content_url(model_id, auth)?;
        let http_resp = self
            .build_generate_content_request(auth, &target_url, &req_body, model_id)?
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        if !http_resp.status().is_success() {
            let status_code = http_resp.status();
            let sanitized_body = crate::providers::read_error_body(http_resp).await;
            anyhow::bail!("Gemini API error ({status_code}): {sanitized_body}");
        }

        let header_id = response_id_from_headers(http_resp.headers());
        let decoded: GenerateContentResponse = http_resp.json().await?;
        let envelope_id = decoded.response_id.clone();
        let unpacked = decoded.into_effective_response();
        let response_id = unpacked
            .response_id
            .as_deref()
            .or(envelope_id.as_deref())
            .and_then(sanitize_provider_response_id)
            .or(header_id);
        let reported_usage = extract_gemini_usage(unpacked.usage_metadata.as_ref());
        let chat_reply = decode_non_stream_response(unpacked)?;
        let final_usage = reported_usage.unwrap_or_else(|| fallback_char_usage(chat_reply.text.as_deref()));

        Ok((chat_reply, final_usage, response_id))
    }

    async fn execute_text_only_generation(
        &self,
        turns: Vec<Content>,
        sys_instruction: Option<Content>,
        model_id: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let (reply, _, _) = self
            .execute_metered_generation(turns, sys_instruction, model_id, temperature, None)
            .await?;
        reply
            .text
            .ok_or_else(|| anyhow::anyhow!("Gemini returned tool invocations when plain text was requested"))
    }
}

#[async_trait]
impl Provider for GeminiProvider {
    fn tool_schema_dialect(&self) -> ToolSchemaDialect {
        ToolSchemaDialect::Gemini
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            native_tool_calling: true,
            vision: true,
        }
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn convert_tools(&self, tools: &[ToolSpec]) -> anyhow::Result<ToolsPayload> {
        let schema_dialect = self.tool_schema_dialect();
        let mut declarations = Vec::with_capacity(tools.len());
        for spec in tools {
            let lowered = schema_dialect
                .wire_schema(&spec.name, &spec.parameters)
                .map_err(|err| crate::providers::ProviderCapabilityError {
                    provider: "gemini".to_string(),
                    capability: "tool_schema_dialect".to_string(),
                    message: err.to_string(),
                })?;
            declarations.push(serde_json::json!({
                "name": spec.name,
                "description": spec.description,
                "parameters": lowered,
            }));
        }
        Ok(ToolsPayload::Gemini {
            function_declarations: declarations,
        })
    }

    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let sys_instruction = system_prompt.map(|prompt| Content {
            role: None,
            parts: vec![RequestPart::Text {
                text: prompt.to_string(),
            }],
        });
        let turns = vec![Content {
            role: Some("user".to_string()),
            parts: encode_user_message_parts(message),
        }];
        self.execute_text_only_generation(turns, sys_instruction, model, temperature)
            .await
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let (sys_instruction, turns) = Self::convert_messages(messages);
        self.execute_text_only_generation(turns, sys_instruction, model, temperature)
            .await
    }

    async fn chat(&self, request: ChatRequest<'_>, model: &str, temperature: f64) -> anyhow::Result<ChatResponse> {
        Ok(self.chat_traced(request, model, temperature).await?.response)
    }

    async fn chat_traced(&self, request: ChatRequest<'_>, model: &str, temperature: f64) -> anyhow::Result<ChatTrace> {
        let started_at = chrono::Utc::now();
        let (sys_instruction, turns) = Self::convert_messages(request.messages);
        let (reply, tokens_used, provider_response_id) = self
            .execute_metered_generation(turns, sys_instruction, model, temperature, request.tools)
            .await?;
        let finished_at = chrono::Utc::now();

        Ok(ChatTrace {
            response: reply,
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
        let mut specs = Vec::with_capacity(tools.len());
        for raw_tool in tools {
            let fn_obj = raw_tool
                .get("function")
                .ok_or_else(|| anyhow::anyhow!("Gemini tool entry lacks 'function' object"))?;
            let fn_name = fn_obj
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("Gemini tool entry lacks 'function.name'"))?;
            let fn_desc = fn_obj
                .get("description")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let fn_params = fn_obj
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({"type": "object"}));
            specs.push(ToolSpec {
                name: fn_name.to_string(),
                description: fn_desc.to_string(),
                parameters: fn_params,
            });
        }

        let (sys_instruction, turns) = Self::convert_messages(messages);
        let (reply, _, _) = self
            .execute_metered_generation(turns, sys_instruction, model, temperature, Some(&specs))
            .await?;
        Ok(reply)
    }

    async fn warmup(&self) -> anyhow::Result<()> {
        super::warmup(&self.build_http_client(), self.auth.as_ref()).await
    }

    fn stream_chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
        options: StreamOptions,
    ) -> BoxStream<'static, StreamResult<StreamChunk>> {
        let lowered_tools = match self.native_tools(options.tools.as_deref()) {
            Ok(groups) => groups,
            Err(err) => {
                let reason = err.to_string();
                return futures_stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };

        let Some(auth) = self.auth.as_ref() else {
            return futures_stream::once(async {
                Err(StreamError::Provider(
                    "Gemini API key not found — configure GEMINI_API_KEY or GOOGLE_API_KEY".into(),
                ))
            })
            .boxed();
        };
        if auth.is_retired_cli_oauth() {
            let notice = crate::auth::terms::GEMINI_CLI_OAUTH_REMOVED.to_string();
            return futures_stream::once(async move { Err(StreamError::Provider(notice)) }).boxed();
        }

        let target_url = match Self::build_stream_url(model, auth) {
            Ok(built) => built,
            Err(err) => {
                let reason = err.to_string();
                return futures_stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };

        let (sys_instruction, turns) = Self::convert_messages(messages);
        let req_body = GenerateContentRequest {
            contents: turns,
            system_instruction: sys_instruction,
            generation_config: GenerationConfig {
                temperature,
                max_output_tokens: GEMINI_DEFAULT_MAX_OUTPUT_TOKENS,
            },
            tools: lowered_tools,
        };

        let client = self.build_http_client();
        let clean_model = Self::format_internal_model_name(model);
        let estimate_tokens = options.count_tokens;
        let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(64);

        crate::providers::parameter_capture::spawn(async move {
            let parameterized = crate::providers::parameter_wire::request(
                "gemini",
                crate::providers::parameter_wire::Format::Gemini,
                &clean_model,
                &req_body,
            )
            .with_default_output_limit();
            let req_builder = client
                .post(&target_url)
                .header("accept", "text/event-stream")
                .json(&parameterized);

            let http_resp = match crate::providers::liveness::CallStart::now()
                .send(STREAM_DECODER_LABEL, req_builder)
                .await
            {
                Ok(resp) => resp,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };

            if !http_resp.status().is_success() {
                let _ = tx
                    .send(Err(crate::providers::stream_api_error("Gemini", http_resp).await))
                    .await;
                return;
            }

            pump_gemini_sse_response(http_resp, estimate_tokens, tx).await;
        });

        futures_stream::unfold(rx, |mut receiver| async move {
            receiver.recv().await.map(|item| (item, receiver))
        })
        .boxed()
    }
}
