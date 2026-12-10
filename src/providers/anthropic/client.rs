//! `AnthropicProvider` implementation over `/v1/messages` with KV-cache breakpoints and SSE tool streaming.

use super::stream::{STREAM_DECODER_LABEL, pump_anthropic_sse_response};
use super::wire::{
    ANTHROPIC_DEFAULT_MAX_TOKENS, AnthropicUsage, ChatRequest, ChatResponse, Message, NativeChatRequest,
    NativeChatResponse, NativeMessage, NativeToolSpec, OwnedNativeToolSpec, StreamingChatRequest, SystemPrompt,
    extract_native_chat_reply, extract_plain_text_reply, lower_anthropic_tools, map_anthropic_history,
    stamp_conversation_breakpoints,
};
#[cfg(test)]
use super::wire::{NativeImageSource, decode_base64_image_uri};
use crate::auth::discovery::is_claude_code_oauth_setup_token;
use crate::llm::route_decision::{
    AttemptStatus, ProviderAttempt, ProviderUsageAccumulator, TokenUsage, sanitize_provider_response_id,
};
#[cfg(test)]
use crate::providers::cache_breakpoints;
use crate::providers::traits::{
    ChatMessage, ChatRequest as ProviderChatRequest, ChatResponse as ProviderChatResponse, ChatTrace, Provider,
    ProviderCapabilities, StreamChunk, StreamError, StreamOptions, StreamResult, response_id_from_headers,
};
use crate::tools::{ToolSchemaDialect, ToolSpec};
use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt};
use parking_lot::Mutex;
use reqwest::Client;
use std::time::Duration;

const DEFAULT_ANTHROPIC_API_BASE: &str = "https://api.anthropic.com";
const ANTHROPIC_API_VERSION: &str = "2023-06-01";
const MISSING_ANTHROPIC_KEY_MSG: &str = "Anthropic credentials not set. Set `api_key` in config.toml or store a Console API key with `prx auth paste-token --provider anthropic`.";

struct StoredCredentialSlot {
    credential: Option<String>,
    refresh_token: Option<String>,
}

/// Anthropic Messages API provider with prompt-cache breakpoints, `$ref` schema lowering,
/// retired setup-token refusal, attempt traces, and incremental SSE tool-use streaming.
pub struct AnthropicProvider {
    credential_slot: Mutex<StoredCredentialSlot>,
    pub(super) base_url: String,
    parameter_provider: crate::providers::ProviderId,
}

impl AnthropicProvider {
    pub fn new(credential: Option<&str>) -> Self {
        Self::with_base_url(credential, None)
    }

    pub fn with_base_url(credential: Option<&str>, base_url: Option<&str>) -> Self {
        let normalized_base = base_url
            .map(|raw| raw.trim_end_matches('/'))
            .unwrap_or(DEFAULT_ANTHROPIC_API_BASE)
            .to_string();
        let trimmed_key = credential
            .map(str::trim)
            .filter(|val| !val.is_empty())
            .map(str::to_owned);

        Self {
            credential_slot: Mutex::new(StoredCredentialSlot {
                credential: trimmed_key,
                refresh_token: None,
            }),
            base_url: normalized_base,
            parameter_provider: crate::providers::ProviderId::of("anthropic"),
        }
    }

    pub fn with_oauth(credential: Option<&str>, refresh_token: Option<String>, _expires_at: Option<i64>) -> Self {
        let trimmed_key = credential
            .map(str::trim)
            .filter(|val| !val.is_empty())
            .map(str::to_owned);

        Self {
            credential_slot: Mutex::new(StoredCredentialSlot {
                credential: trimmed_key,
                refresh_token,
            }),
            base_url: DEFAULT_ANTHROPIC_API_BASE.to_string(),
            parameter_provider: crate::providers::ProviderId::of("anthropic"),
        }
    }

    pub(crate) fn with_parameter_provider(mut self, provider_label: &str) -> Self {
        self.parameter_provider = crate::providers::ProviderId::of(provider_label);
        self
    }

    #[cfg(test)]
    pub(super) fn credential(&self) -> Option<String> {
        self.credential_slot.lock().credential.clone()
    }

    pub(super) fn is_setup_token(token: &str) -> bool {
        is_claude_code_oauth_setup_token(token)
    }

    /// Resolve a Console API key while refusing retired Claude subscription setup-tokens or OAuth refresh tokens.
    pub(super) fn ensure_fresh_credential(&self) -> anyhow::Result<String> {
        let guard = self.credential_slot.lock();
        if guard.refresh_token.is_some() || guard.credential.as_deref().is_some_and(Self::is_setup_token) {
            anyhow::bail!("{}", crate::auth::terms::ANTHROPIC_SUBSCRIPTION_REMOVED);
        }
        guard
            .credential
            .clone()
            .ok_or_else(|| anyhow::anyhow!(MISSING_ANTHROPIC_KEY_MSG))
    }

    fn refuse_retired_oauth_refresh(&self) -> anyhow::Result<String> {
        anyhow::bail!("{}", crate::auth::terms::ANTHROPIC_SUBSCRIPTION_REMOVED)
    }

    pub(super) fn apply_auth(&self, builder: reqwest::RequestBuilder, credential: &str) -> reqwest::RequestBuilder {
        if Self::is_setup_token(credential) {
            builder
        } else {
            builder.header("x-api-key", credential)
        }
    }

    #[cfg(test)]
    pub(super) const fn should_cache_system(text: &str) -> bool {
        cache_breakpoints::should_cache_system(text)
    }

    #[cfg(test)]
    pub(super) fn should_cache_conversation(messages: &[ChatMessage]) -> bool {
        cache_breakpoints::should_cache_conversation(messages.iter().filter(|m| m.role != "system").count())
    }

    pub(super) fn apply_conversation_breakpoints(messages: &[ChatMessage], native: &mut [NativeMessage]) {
        stamp_conversation_breakpoints(messages, native);
    }

    #[cfg(test)]
    pub(super) fn parse_anthropic_image_source(image_ref: &str) -> Option<NativeImageSource> {
        decode_base64_image_uri(image_ref)
    }

    pub(super) fn convert_tools<'a>(
        &self,
        tools: Option<&'a [ToolSpec]>,
    ) -> anyhow::Result<Option<Vec<NativeToolSpec<'a>>>> {
        lower_anthropic_tools(self.tool_schema_dialect(), tools)
    }

    pub(super) fn convert_messages(messages: &[ChatMessage]) -> (Option<SystemPrompt>, Vec<NativeMessage>) {
        map_anthropic_history(messages)
    }

    pub(super) fn parse_native_response(response: NativeChatResponse) -> ProviderChatResponse {
        extract_native_chat_reply(response)
    }

    fn messages_url(&self) -> String {
        format!("{}/v1/messages", self.base_url)
    }

    pub(super) fn http_client(&self) -> Client {
        match crate::config::build_runtime_proxy_client_with_connect_timeout("provider.anthropic", 10) {
            Ok(client) => client,
            Err(err) => {
                tracing::error!(
                    "proxy client setup failed for provider.anthropic, falling back to direct client: {err}"
                );
                crate::prx_http_client()
            }
        }
    }

    fn streaming_http_client(&self) -> Client {
        let base_builder = Client::builder().connect_timeout(Duration::from_secs(10));
        match crate::config::apply_runtime_proxy_to_builder(base_builder, "provider.anthropic").build() {
            Ok(client) => client,
            Err(err) => {
                tracing::error!(
                    "streaming proxy client setup failed for provider.anthropic, falling back to direct client: {err}"
                );
                Client::builder()
                    .user_agent(crate::PRX_USER_AGENT)
                    .connect_timeout(Duration::from_secs(10))
                    .build()
                    .unwrap_or_else(|_| crate::prx_http_client())
            }
        }
    }

    async fn execute_metered_chat(
        &self,
        request: ProviderChatRequest<'_>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<(ProviderChatResponse, TokenUsage, Option<String>)> {
        let lowered_tools = self.convert_tools(request.tools)?;
        let api_key = self.ensure_fresh_credential()?;
        let (sys_prompt, mut wire_messages) = Self::convert_messages(request.messages);
        Self::apply_conversation_breakpoints(request.messages, &mut wire_messages);

        let body = NativeChatRequest {
            model: model.to_string(),
            max_tokens: ANTHROPIC_DEFAULT_MAX_TOKENS,
            system: sys_prompt,
            messages: wire_messages,
            temperature,
            tools: lowered_tools,
        };

        let parameterized = crate::providers::parameter_wire::request_for(
            &self.parameter_provider,
            crate::providers::parameter_wire::Format::Anthropic,
            &body.model,
            &body,
        )
        .with_default_output_limit();

        let builder = self
            .http_client()
            .post(self.messages_url())
            .header("anthropic-version", ANTHROPIC_API_VERSION)
            .header("content-type", "application/json")
            .json(&parameterized);

        let mut http_resp = self.apply_auth(builder, &api_key).send().await?;
        if http_resp.status() == reqwest::StatusCode::UNAUTHORIZED
            && let Ok(refreshed_key) = self.refuse_retired_oauth_refresh()
        {
            let retry_payload = crate::providers::parameter_wire::request_for(
                &self.parameter_provider,
                crate::providers::parameter_wire::Format::Anthropic,
                &body.model,
                &body,
            )
            .with_default_output_limit()
            .without_recording();
            let retry_builder = self
                .http_client()
                .post(self.messages_url())
                .header("anthropic-version", ANTHROPIC_API_VERSION)
                .header("content-type", "application/json")
                .json(&retry_payload);
            http_resp = self.apply_auth(retry_builder, &refreshed_key).send().await?;
        }
        if !http_resp.status().is_success() {
            return Err(crate::providers::api_error("Anthropic", http_resp).await);
        }

        let header_id = response_id_from_headers(http_resp.headers());
        let decoded: NativeChatResponse = http_resp.json().await?;
        let response_id = decoded
            .id
            .as_deref()
            .and_then(sanitize_provider_response_id)
            .or(header_id);
        let reported_usage = decoded.usage.map(AnthropicUsage::into_reported);
        let parsed = Self::parse_native_response(decoded);

        let final_usage = reported_usage.unwrap_or_else(|| {
            let visible_chars = parsed.text.as_deref().map_or(0, |s| s.chars().count());
            let thought_chars = parsed.reasoning_content.as_deref().map_or(0, |s| s.chars().count());
            ProviderUsageAccumulator::new()
                .finish_or_estimate_completion_chars(visible_chars.saturating_add(thought_chars))
        });

        Ok((parsed, final_usage, response_id))
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn tool_schema_dialect(&self) -> ToolSchemaDialect {
        ToolSchemaDialect::NoRootCombinators
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            native_tool_calling: true,
            vision: true,
        }
    }

    fn supports_native_tools(&self) -> bool {
        true
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let api_key = self.ensure_fresh_credential()?;
        let payload = ChatRequest {
            model: model.to_string(),
            max_tokens: ANTHROPIC_DEFAULT_MAX_TOKENS,
            system: system_prompt.map(str::to_owned),
            messages: vec![Message {
                role: "user".to_string(),
                content: message.to_string(),
            }],
            temperature,
        };

        let parameterized = crate::providers::parameter_wire::request_for(
            &self.parameter_provider,
            crate::providers::parameter_wire::Format::Anthropic,
            &payload.model,
            &payload,
        )
        .with_default_output_limit();

        let builder = self
            .http_client()
            .post(self.messages_url())
            .header("anthropic-version", ANTHROPIC_API_VERSION)
            .header("content-type", "application/json")
            .json(&parameterized);

        let mut http_resp = self.apply_auth(builder, &api_key).send().await?;
        if http_resp.status() == reqwest::StatusCode::UNAUTHORIZED
            && let Ok(refreshed_key) = self.refuse_retired_oauth_refresh()
        {
            let retry_payload = crate::providers::parameter_wire::request_for(
                &self.parameter_provider,
                crate::providers::parameter_wire::Format::Anthropic,
                &payload.model,
                &payload,
            )
            .with_default_output_limit()
            .without_recording();
            let retry_builder = self
                .http_client()
                .post(self.messages_url())
                .header("anthropic-version", ANTHROPIC_API_VERSION)
                .header("content-type", "application/json")
                .json(&retry_payload);
            http_resp = self.apply_auth(retry_builder, &refreshed_key).send().await?;
        }
        if !http_resp.status().is_success() {
            return Err(crate::providers::api_error("Anthropic", http_resp).await);
        }

        let decoded: ChatResponse = http_resp.json().await?;
        extract_plain_text_reply(decoded)
    }

    async fn chat(
        &self,
        request: ProviderChatRequest<'_>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<ProviderChatResponse> {
        let (reply, _, _) = self.execute_metered_chat(request, model, temperature).await?;
        Ok(reply)
    }

    async fn chat_traced(
        &self,
        request: ProviderChatRequest<'_>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<ChatTrace> {
        let started_at = chrono::Utc::now();
        let (reply, tokens_used, provider_response_id) = self.execute_metered_chat(request, model, temperature).await?;
        let finished_at = chrono::Utc::now();

        Ok(ChatTrace {
            response: reply,
            attempts: vec![ProviderAttempt {
                seq: 1,
                provider: "anthropic".to_string(),
                model: model.to_string(),
                started_at,
                finished_at,
                status: AttemptStatus::Success,
                error_class: None,
                error_message: None,
                provider_response_id,
            }],
            final_provider: "anthropic".to_string(),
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
    ) -> anyhow::Result<ProviderChatResponse> {
        let specs: Vec<ToolSpec> = tools
            .iter()
            .filter_map(|raw| {
                let Some(fn_obj) = raw.get("function") else {
                    tracing::warn!("Skipping malformed Anthropic tool entry without 'function' object");
                    return None;
                };
                let Some(fn_name) = fn_obj.get("name").and_then(serde_json::Value::as_str) else {
                    tracing::warn!("Skipping malformed Anthropic tool entry without string 'name'");
                    return None;
                };
                Some(ToolSpec {
                    name: fn_name.to_string(),
                    description: fn_obj
                        .get("description")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    parameters: fn_obj
                        .get("parameters")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({"type": "object"})),
                })
            })
            .collect();

        self.chat(
            ProviderChatRequest {
                messages,
                tools: (!specs.is_empty()).then_some(&specs),
            },
            model,
            temperature,
        )
        .await
    }

    async fn warmup(&self) -> anyhow::Result<()> {
        let maybe_key = self.credential_slot.lock().credential.clone();
        if let Some(api_key) = maybe_key {
            let builder = self
                .http_client()
                .post(self.messages_url())
                .header("anthropic-version", ANTHROPIC_API_VERSION);
            let _ = self.apply_auth(builder, &api_key).send().await?;
        }
        Ok(())
    }

    fn stream_chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
        options: StreamOptions,
    ) -> BoxStream<'static, StreamResult<StreamChunk>> {
        let owned_tools = match self.convert_tools(options.tools.as_deref()) {
            Ok(opt) => opt.map(|list| list.into_iter().map(OwnedNativeToolSpec::from).collect::<Vec<_>>()),
            Err(err) => {
                let reason = err.to_string();
                return stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };

        let api_key = match self.ensure_fresh_credential() {
            Ok(key) => key,
            Err(err) => {
                let reason = err.to_string();
                return stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };

        let (sys_prompt, mut wire_messages) = Self::convert_messages(messages);
        Self::apply_conversation_breakpoints(messages, &mut wire_messages);

        let endpoint = self.messages_url();
        let client = self.streaming_http_client();
        let parameter_provider = self.parameter_provider.clone();
        let estimate_tokens = options.count_tokens;

        let payload = StreamingChatRequest {
            model: model.to_string(),
            max_tokens: ANTHROPIC_DEFAULT_MAX_TOKENS,
            system: sys_prompt,
            messages: wire_messages,
            temperature,
            tools: owned_tools,
            stream: true,
        };

        let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(64);
        crate::providers::compatible::spawn_until_closed(tx.clone(), async move {
            let parameterized = crate::providers::parameter_wire::request_for(
                &parameter_provider,
                crate::providers::parameter_wire::Format::Anthropic,
                &payload.model,
                &payload,
            )
            .with_default_output_limit();

            let mut req_builder = client
                .post(&endpoint)
                .header("anthropic-version", ANTHROPIC_API_VERSION)
                .header("content-type", "application/json")
                .header("accept", "text/event-stream")
                .json(&parameterized);

            if !Self::is_setup_token(&api_key) {
                req_builder = req_builder.header("x-api-key", &api_key);
            }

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
                    .send(Err(crate::providers::stream_api_error("Anthropic", http_resp).await))
                    .await;
                return;
            }

            pump_anthropic_sse_response(http_resp, estimate_tokens, tx).await;
        });

        stream::unfold(rx, |mut receiver| async move {
            receiver.recv().await.map(|item| (item, receiver))
        })
        .boxed()
    }
}
