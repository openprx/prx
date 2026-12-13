//! `OpenRouterProvider` HTTP and SSE implementation with app-identity headers and cache marks.

#[cfg(test)]
use super::wire::{FullOpenRouterReplyMessage, OpenRouterWireMessage, map_openrouter_messages};
use super::wire::{
    FullOpenRouterRequest, FullOpenRouterResponse, OpenRouterToolSpec, OpenRouterUsage, PlainChatRequest,
    PlainChatResponse, PlainMessage, UsageIncludeOption, build_openrouter_chat_response, lower_openrouter_tools,
    map_openrouter_messages_for_model,
};
use crate::llm::route_decision::{AttemptStatus, ProviderAttempt, TokenUsage, sanitize_provider_response_id};
use crate::providers::traits::{
    ChatMessage, ChatRequest as ProviderChatRequest, ChatResponse as ProviderChatResponse, ChatTrace, Provider,
    ProviderCapabilities, StreamChunk, StreamError, StreamOptions, StreamResult,
};
use crate::tools::{ToolSchemaDialect, ToolSpec};
use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use reqwest::Client;

const OPENROUTER_COMPLETIONS_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
const OPENROUTER_KEY_PROBE_URL: &str = "https://openrouter.ai/api/v1/auth/key";
const MISSING_OPENROUTER_KEY_MSG: &str =
    "OpenRouter API key not set. Set `api_key` in config.toml or run `prx auth paste-token --provider openrouter`.";

/// OpenRouter multi-model router adapter with prompt-cache keys, `anthropic/` cache breakpoints,
/// optional `HTTP-Referer` / `X-Title` headers, and usage accounting.
pub struct OpenRouterProvider {
    pub(super) credential: Option<String>,
    app_identification: bool,
    #[cfg(test)]
    pub(super) chat_endpoint: Option<String>,
}

impl OpenRouterProvider {
    pub fn new(credential: Option<&str>) -> Self {
        Self {
            credential: credential.map(str::to_owned),
            app_identification: true,
            #[cfg(test)]
            chat_endpoint: None,
        }
    }

    #[must_use]
    pub const fn with_app_identification(mut self, enabled: bool) -> Self {
        self.app_identification = enabled;
        self
    }

    fn identity_headers(&self) -> reqwest::header::HeaderMap {
        crate::providers::app_identity::app_identity_headers(self.app_identification)
    }

    fn require_api_key(&self) -> anyhow::Result<&str> {
        self.credential
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!(MISSING_OPENROUTER_KEY_MSG))
    }

    pub(super) fn convert_tools(
        &self,
        tools: Option<&[ToolSpec]>,
        model: &str,
    ) -> anyhow::Result<Option<Vec<OpenRouterToolSpec>>> {
        lower_openrouter_tools(self.tool_schema_dialect_for(model), tools)
    }

    #[cfg(test)]
    pub(super) fn convert_messages(messages: &[ChatMessage]) -> Vec<OpenRouterWireMessage> {
        map_openrouter_messages(messages)
    }

    #[cfg(test)]
    pub(super) fn parse_native_response(msg: FullOpenRouterReplyMessage) -> ProviderChatResponse {
        build_openrouter_chat_response(msg)
    }

    const fn target_chat_url(&self) -> &str {
        #[cfg(test)]
        if let Some(custom) = &self.chat_endpoint {
            return custom.as_str();
        }
        OPENROUTER_COMPLETIONS_URL
    }

    fn build_http_client(&self) -> Client {
        match crate::config::build_runtime_proxy_client_with_connect_timeout("provider.openrouter", 10) {
            Ok(client) => client,
            Err(err) => {
                tracing::error!(
                    "proxy client setup failed for provider.openrouter, falling back to direct client: {err}"
                );
                crate::prx_http_client()
            }
        }
    }

    async fn execute_metered_chat(
        &self,
        request: ProviderChatRequest<'_>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<(ProviderChatResponse, TokenUsage, Option<String>)> {
        let lowered_tools = self.convert_tools(request.tools, model)?;
        let api_key = self.require_api_key()?;

        let body = FullOpenRouterRequest {
            model: model.to_string(),
            messages: map_openrouter_messages_for_model(request.messages, model),
            temperature,
            stream: false,
            usage: None,
            tool_choice: lowered_tools.as_ref().map(|_| "auto".to_string()),
            tools: lowered_tools,
            prompt_cache_key: crate::providers::current_prompt_cache_key(),
        };

        let endpoint = self.target_chat_url();
        let parameterized = crate::providers::parameter_wire::request(
            "openrouter",
            crate::providers::parameter_wire::Format::OpenRouter,
            &body.model,
            &body,
        );
        let accounted_resp = crate::providers::attempt_accounting::send_json(
            self.build_http_client()
                .post(endpoint)
                .header("Authorization", format!("Bearer {api_key}"))
                .headers(self.identity_headers()),
            model,
            endpoint,
            Some(api_key),
            &parameterized,
            crate::providers::attempt_accounting::PhysicalKind::Chat,
        )
        .await?;

        if !accounted_resp.status().is_success() {
            return Err(accounted_resp.api_error("OpenRouter").await);
        }

        let header_id = accounted_resp.header_response_id();
        let decoded: FullOpenRouterResponse = accounted_resp.json().await?;
        let response_id = decoded
            .id
            .as_deref()
            .and_then(sanitize_provider_response_id)
            .or(header_id);
        let first_msg = decoded
            .choices
            .into_iter()
            .next()
            .map(|c| c.message)
            .ok_or_else(|| anyhow::anyhow!("No response from OpenRouter"))?;
        let tokens_used = decoded.usage.map(OpenRouterUsage::into_token_usage).unwrap_or_default();

        Ok((build_openrouter_chat_response(first_msg), tokens_used, response_id))
    }

    async fn dispatch_plain_messages(
        &self,
        wire_messages: Vec<PlainMessage>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let api_key = self.require_api_key()?;
        let body = PlainChatRequest {
            model: model.to_string(),
            messages: wire_messages,
            temperature,
            prompt_cache_key: crate::providers::current_prompt_cache_key(),
        };

        let endpoint = self.target_chat_url();
        let parameterized = crate::providers::parameter_wire::request(
            "openrouter",
            crate::providers::parameter_wire::Format::OpenRouter,
            &body.model,
            &body,
        );
        let accounted_resp = crate::providers::attempt_accounting::send_json(
            self.build_http_client()
                .post(endpoint)
                .header("Authorization", format!("Bearer {api_key}"))
                .headers(self.identity_headers()),
            model,
            endpoint,
            Some(api_key),
            &parameterized,
            crate::providers::attempt_accounting::PhysicalKind::Chat,
        )
        .await?;

        if !accounted_resp.status().is_success() {
            return Err(accounted_resp.api_error("OpenRouter").await);
        }

        let decoded: PlainChatResponse = accounted_resp.json().await?;
        decoded
            .choices
            .into_iter()
            .next()
            .map(|c| c.message.content.unwrap_or_default())
            .ok_or_else(|| anyhow::anyhow!("No response from OpenRouter"))
    }
}

#[async_trait]
impl Provider for OpenRouterProvider {
    fn accounting_targets(&self, model: &str) -> Option<crate::providers::AccountingTargets> {
        Some(crate::providers::AccountingTargets::chat(
            model,
            vec![self.target_chat_url().to_owned()],
            self.credential.as_deref(),
        ))
    }

    fn supports_attempt_accounting(&self) -> bool {
        true
    }

    fn tool_schema_dialect_for(&self, model: &str) -> ToolSchemaDialect {
        crate::providers::catalog::builtin_tool_schema_dialect(&crate::providers::ProviderId::of("openrouter"), model)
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

    async fn warmup(&self) -> anyhow::Result<()> {
        if let Some(api_key) = self.credential.as_ref() {
            self.build_http_client()
                .get(OPENROUTER_KEY_PROBE_URL)
                .header("Authorization", format!("Bearer {api_key}"))
                .send()
                .await?
                .error_for_status()?;
        }
        Ok(())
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

        let mut wire_messages = Vec::with_capacity(2);
        if let Some(sys) = system_prompt {
            wire_messages.push(PlainMessage {
                role: "system".to_string(),
                content: sys.to_string(),
            });
        }
        wire_messages.push(PlainMessage {
            role: "user".to_string(),
            content: message.to_string(),
        });

        self.dispatch_plain_messages(wire_messages, model, temperature).await
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        if crate::multimodal::count_image_markers(messages) > 0 {
            let (reply, _, _) = self
                .execute_metered_chat(ProviderChatRequest { messages, tools: None }, model, temperature)
                .await?;
            return Ok(reply.text.unwrap_or_default());
        }

        let wire_messages = messages
            .iter()
            .map(|entry| PlainMessage {
                role: entry.role.clone(),
                content: entry.content.clone(),
            })
            .collect();

        self.dispatch_plain_messages(wire_messages, model, temperature).await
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

        Ok(ChatTrace {
            response: reply,
            attempts: vec![ProviderAttempt {
                seq: 1,
                provider: "openrouter".to_string(),
                model: model.to_string(),
                started_at,
                finished_at: chrono::Utc::now(),
                status: AttemptStatus::Success,
                error_class: None,
                error_message: None,
                provider_response_id,
            }],
            final_provider: "openrouter".to_string(),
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
                let fn_obj = raw.get("function")?;
                Some(ToolSpec {
                    name: fn_obj.get("name")?.as_str()?.to_owned(),
                    description: fn_obj
                        .get("description")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    parameters: fn_obj
                        .get("parameters")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({})),
                })
            })
            .collect();

        self.chat(
            ProviderChatRequest {
                messages,
                tools: Some(&specs),
            },
            model,
            temperature,
        )
        .await
    }

    fn stream_chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let lowered_tools = match self.convert_tools(options.tools.as_deref(), model) {
            Ok(defs) => defs,
            Err(err) => {
                let reason = err.to_string();
                return stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };

        let Some(api_key) = self.credential.clone() else {
            return stream::once(async { Err(StreamError::Provider(MISSING_OPENROUTER_KEY_MSG.to_string())) }).boxed();
        };

        let body = FullOpenRouterRequest {
            model: model.to_string(),
            messages: map_openrouter_messages_for_model(messages, model),
            temperature,
            stream: true,
            usage: Some(UsageIncludeOption { include: true }),
            tool_choice: lowered_tools.as_ref().map(|_| "auto".to_string()),
            tools: lowered_tools,
            prompt_cache_key: crate::providers::current_prompt_cache_key(),
        };

        let client = self.build_http_client();
        let identity_headers = self.identity_headers();
        let estimate_tokens = options.count_tokens;
        let endpoint = self.target_chat_url().to_owned();

        let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(100);
        crate::providers::compatible::spawn_until_closed(tx.clone(), async move {
            let req_builder = client
                .post(endpoint)
                .header("Authorization", format!("Bearer {api_key}"))
                .headers(identity_headers)
                .header("Accept", "text/event-stream")
                .json(&crate::providers::parameter_wire::request(
                    "openrouter",
                    crate::providers::parameter_wire::Format::OpenRouter,
                    &body.model,
                    &body,
                ));

            let http_resp = match crate::providers::liveness::CallStart::now()
                .send("OpenRouter", req_builder)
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
                    .send(Err(crate::providers::stream_api_error("OpenRouter", http_resp).await))
                    .await;
                return;
            }

            crate::providers::compatible::forward_stream_until_closed(
                crate::providers::compatible::sse_bytes_to_chunks(http_resp, estimate_tokens),
                &tx,
            )
            .await;
        });

        stream::unfold(rx, |mut receiver| async move {
            receiver.recv().await.map(|item| (item, receiver))
        })
        .boxed()
    }

    fn stream_chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: f64,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let mut history = Vec::with_capacity(2);
        if let Some(sys) = system_prompt {
            history.push(ChatMessage::system(sys));
        }
        history.push(ChatMessage::user(message));
        self.stream_chat_with_history(&history, model, temperature, options)
    }
}
