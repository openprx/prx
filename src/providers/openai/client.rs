//! `OpenAiProvider` adapter implementation over `/chat/completions` and `/models`.

use super::stream::{STREAM_DECODER_LABEL, pump_openai_sse_response};
use super::wire::{
    ChatRequest, ChatResponse, Message, NativeChatRequest, NativeChatResponse, NativeMessage, NativeResponseMessage,
    NativeToolSpec, OpenAiUsage, StreamUsageOptions, StreamingChatRequest, build_provider_chat_response,
    lower_openai_tools, map_openai_messages, parse_native_tool_spec,
};
use crate::llm::route_decision::{
    AttemptStatus, ProviderAttempt, ProviderUsageAccumulator, TokenUsage, sanitize_provider_response_id,
};
use crate::providers::traits::{
    ChatMessage, ChatRequest as ProviderChatRequest, ChatResponse as ProviderChatResponse, ChatTrace, Provider,
    ProviderCapabilities, StreamChunk, StreamError, StreamOptions, StreamResult,
};
use crate::tools::ToolSpec;
use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt};
use reqwest::Client;
use std::time::Duration;

const DEFAULT_OPENAI_API_BASE: &str = "https://api.openai.com/v1";
const MISSING_OPENAI_KEY_MSG: &str =
    "OpenAI API key not set. Set `api_key` in config.toml or run `prx auth paste-token --provider openai`.";

/// Native OpenAI Chat Completions provider with prompt-cache keys, attempt accounting, and SSE tool streaming.
pub struct OpenAiProvider {
    parameter_provider: crate::providers::ProviderId,
    base_url: String,
    pub(super) credential: Option<String>,
}

impl OpenAiProvider {
    pub fn new(credential: Option<&str>) -> Self {
        Self::with_base_url(None, credential)
    }

    pub fn with_base_url(base_url: Option<&str>, credential: Option<&str>) -> Self {
        let normalized_base = base_url
            .map(|raw| raw.trim_end_matches('/').to_string())
            .unwrap_or_else(|| DEFAULT_OPENAI_API_BASE.to_string());
        Self {
            parameter_provider: crate::providers::ProviderId::of("openai"),
            base_url: normalized_base,
            credential: credential.map(str::to_owned),
        }
    }

    pub(crate) fn with_parameter_provider(mut self, provider_label: &str) -> Self {
        self.parameter_provider = crate::providers::ProviderId::of(provider_label);
        self
    }

    fn require_api_key(&self) -> anyhow::Result<&str> {
        self.credential
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!(MISSING_OPENAI_KEY_MSG))
    }

    fn convert_tools(&self, tools: Option<&[ToolSpec]>) -> anyhow::Result<Option<Vec<NativeToolSpec>>> {
        lower_openai_tools(self.tool_schema_dialect(), tools)
    }

    pub(super) fn convert_messages(messages: &[ChatMessage]) -> Vec<NativeMessage> {
        map_openai_messages(messages)
    }

    pub(super) fn parse_native_response(message: NativeResponseMessage) -> ProviderChatResponse {
        build_provider_chat_response(message)
    }

    fn completions_url(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }

    fn build_http_client(&self) -> Client {
        match crate::config::build_runtime_proxy_client_with_connect_timeout("provider.openai", 10) {
            Ok(client) => client,
            Err(err) => {
                tracing::error!("proxy client setup failed for provider.openai, falling back to direct client: {err}");
                crate::prx_http_client()
            }
        }
    }

    fn build_streaming_http_client(&self) -> Client {
        let base_builder = Client::builder().connect_timeout(Duration::from_secs(10));
        match crate::config::apply_runtime_proxy_to_builder(base_builder, "provider.openai").build() {
            Ok(client) => client,
            Err(err) => {
                tracing::error!(
                    "streaming proxy client setup failed for provider.openai, falling back to direct client: {err}"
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
        let api_key = self.require_api_key()?;
        let body = NativeChatRequest {
            model: model.to_string(),
            messages: Self::convert_messages(request.messages),
            temperature,
            tool_choice: lowered_tools.as_ref().map(|_| "auto".to_string()),
            tools: lowered_tools,
            prompt_cache_key: crate::providers::current_prompt_cache_key(),
        };

        let endpoint = self.completions_url();
        let parameterized = crate::providers::parameter_wire::request_for(
            &self.parameter_provider,
            crate::providers::parameter_wire::Format::OpenAiChat,
            &body.model,
            &body,
        );
        let accounted_resp = crate::providers::attempt_accounting::send_json(
            self.build_http_client()
                .post(&endpoint)
                .header("Authorization", format!("Bearer {api_key}")),
            model,
            &endpoint,
            Some(api_key),
            &parameterized,
            crate::providers::attempt_accounting::PhysicalKind::Chat,
        )
        .await?;

        if !accounted_resp.status().is_success() {
            return Err(accounted_resp.api_error("OpenAI").await);
        }

        let header_id = accounted_resp.header_response_id();
        let decoded: NativeChatResponse = accounted_resp.json().await?;
        let response_id = decoded
            .id
            .as_deref()
            .and_then(sanitize_provider_response_id)
            .or(header_id);
        let reported_usage = decoded.usage.and_then(OpenAiUsage::into_reported);
        let first_msg = decoded
            .choices
            .into_iter()
            .next()
            .map(|choice| choice.message)
            .ok_or_else(|| anyhow::anyhow!("No response from OpenAI"))?;
        let parsed = Self::parse_native_response(first_msg);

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
impl Provider for OpenAiProvider {
    fn accounting_targets(&self, model: &str) -> Option<crate::providers::AccountingTargets> {
        Some(crate::providers::AccountingTargets::chat(
            model,
            vec![self.completions_url()],
            self.credential.as_deref(),
        ))
    }

    fn supports_attempt_accounting(&self) -> bool {
        true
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
        if !crate::multimodal::parse_image_markers(message).1.is_empty() {
            let mut turns = Vec::with_capacity(2);
            if let Some(sys) = system_prompt {
                turns.push(ChatMessage::system(sys));
            }
            turns.push(ChatMessage::user(message));
            let (reply, _, _) = self
                .execute_metered_chat(
                    ProviderChatRequest {
                        messages: &turns,
                        tools: None,
                    },
                    model,
                    temperature,
                )
                .await?;
            return Ok(reply.text.unwrap_or_default());
        }

        let api_key = self.require_api_key()?;
        let mut wire_messages = Vec::with_capacity(2);
        if let Some(sys) = system_prompt {
            wire_messages.push(Message {
                role: "system".to_string(),
                content: sys.to_string(),
            });
        }
        wire_messages.push(Message {
            role: "user".to_string(),
            content: message.to_string(),
        });

        let payload = ChatRequest {
            model: model.to_string(),
            messages: wire_messages,
            temperature,
            prompt_cache_key: crate::providers::current_prompt_cache_key(),
        };

        let http_resp = self
            .build_http_client()
            .post(self.completions_url())
            .header("Authorization", format!("Bearer {api_key}"))
            .json(&crate::providers::parameter_wire::request_for(
                &self.parameter_provider,
                crate::providers::parameter_wire::Format::OpenAiChat,
                &payload.model,
                &payload,
            ))
            .send()
            .await?;

        if !http_resp.status().is_success() {
            return Err(crate::providers::api_error("OpenAI", http_resp).await);
        }

        let decoded: ChatResponse = http_resp.json().await?;
        let first_msg = decoded
            .choices
            .into_iter()
            .next()
            .map(|c| c.message)
            .ok_or_else(|| anyhow::anyhow!("No response from OpenAI"))?;

        let visible = first_msg.visible_content();
        if visible.is_empty()
            && let Some(thought) = first_msg.reasoning()
        {
            tracing::warn!(
                reasoning_chars = thought.chars().count(),
                "OpenAI returned reasoning_content without visible text; chat_with_system omits reasoning"
            );
        }
        Ok(visible)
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
                provider: "openai".to_string(),
                model: model.to_string(),
                started_at,
                finished_at,
                status: AttemptStatus::Success,
                error_class: None,
                error_message: None,
                provider_response_id,
            }],
            final_provider: "openai".to_string(),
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
        let api_key = self.require_api_key()?;
        let parsed_tools = if tools.is_empty() {
            None
        } else {
            Some(
                tools
                    .iter()
                    .cloned()
                    .map(parse_native_tool_spec)
                    .collect::<anyhow::Result<Vec<_>>>()?,
            )
        };

        let body = NativeChatRequest {
            model: model.to_string(),
            messages: Self::convert_messages(messages),
            temperature,
            tool_choice: parsed_tools.as_ref().map(|_| "auto".to_string()),
            tools: parsed_tools,
            prompt_cache_key: crate::providers::current_prompt_cache_key(),
        };

        let http_resp = self
            .build_http_client()
            .post(self.completions_url())
            .header("Authorization", format!("Bearer {api_key}"))
            .json(&crate::providers::parameter_wire::request_for(
                &self.parameter_provider,
                crate::providers::parameter_wire::Format::OpenAiChat,
                &body.model,
                &body,
            ))
            .send()
            .await?;

        if !http_resp.status().is_success() {
            return Err(crate::providers::api_error("OpenAI", http_resp).await);
        }

        let decoded: NativeChatResponse = http_resp.json().await?;
        let first_msg = decoded
            .choices
            .into_iter()
            .next()
            .map(|c| c.message)
            .ok_or_else(|| anyhow::anyhow!("No response from OpenAI"))?;
        Ok(Self::parse_native_response(first_msg))
    }

    async fn warmup(&self) -> anyhow::Result<()> {
        if let Some(api_key) = self.credential.as_ref() {
            self.build_http_client()
                .get(format!("{}/models", self.base_url))
                .header("Authorization", format!("Bearer {api_key}"))
                .send()
                .await?
                .error_for_status()?;
        }
        Ok(())
    }

    fn stream_chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: f64,
        options: StreamOptions,
    ) -> BoxStream<'static, StreamResult<StreamChunk>> {
        let mut history = Vec::with_capacity(2);
        if let Some(sys) = system_prompt {
            history.push(ChatMessage::system(sys));
        }
        history.push(ChatMessage::user(message));
        self.stream_chat_with_history(&history, model, temperature, options)
    }

    fn stream_chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
        options: StreamOptions,
    ) -> BoxStream<'static, StreamResult<StreamChunk>> {
        let lowered_tools = match self.convert_tools(options.tools.as_deref()) {
            Ok(defs) => defs,
            Err(err) => {
                let reason = err.to_string();
                return stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };

        let Some(api_key) = self.credential.clone() else {
            return stream::once(async { Err(StreamError::Provider("OpenAI API key not set".to_string())) }).boxed();
        };

        let wire_messages = Self::convert_messages(messages);
        let endpoint = self.completions_url();
        let client = self.build_streaming_http_client();
        let parameter_provider = self.parameter_provider.clone();
        let estimate_tokens = options.count_tokens;

        let payload = StreamingChatRequest {
            model: model.to_string(),
            messages: wire_messages,
            temperature,
            tool_choice: lowered_tools.as_ref().map(|_| "auto".to_string()),
            tools: lowered_tools,
            prompt_cache_key: crate::providers::current_prompt_cache_key(),
            stream: true,
            stream_options: StreamUsageOptions { include_usage: true },
        };

        let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(64);
        crate::providers::compatible::spawn_until_closed(tx.clone(), async move {
            let req_builder = client
                .post(&endpoint)
                .header("Authorization", format!("Bearer {api_key}"))
                .header("Accept", "text/event-stream")
                .json(&crate::providers::parameter_wire::request_for(
                    &parameter_provider,
                    crate::providers::parameter_wire::Format::OpenAiChat,
                    &payload.model,
                    &payload,
                ));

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
                    .send(Err(crate::providers::stream_api_error("OpenAI", http_resp).await))
                    .await;
                return;
            }

            pump_openai_sse_response(http_resp, estimate_tokens, tx).await;
        });

        stream::unfold(rx, |mut receiver| async move {
            receiver.recv().await.map(|item| (item, receiver))
        })
        .boxed()
    }
}
