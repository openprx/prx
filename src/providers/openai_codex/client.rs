//! `OpenAiCodexProvider` implementation backed by `AuthService` SIWC OAuth and `/v1/responses`.

use super::input::{ResponsesInputItem, build_responses_input, build_single_user_responses_input};
use super::stream::{
    BufferedResponsesMeta, STREAM_DECODER_LABEL, decode_responses_body_with_meta, responses_stream_to_chunks,
};
use super::wire::{
    ResponsesRequest, ResponsesResponse, bare_model_name, extract_responses_text, extract_tool_calls,
    lower_codex_tools, request_options, resolve_instructions, sanitize_codex_tools, validate_raw_function_tool,
};
use crate::auth::AuthService;
use crate::llm::route_decision::{AttemptStatus, ProviderAttempt, ProviderUsageAccumulator};
use crate::providers::ProviderRuntimeOptions;
use crate::providers::traits::{
    ChatMessage, ChatRequest as ProviderChatRequest, ChatResponse as ProviderChatResponse, ChatTrace, Provider,
    ProviderCapabilities, StreamChunk, StreamError, StreamOptions, StreamResult,
};
use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use reqwest::Client;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

const RESPONSES_API_URL: &str = "https://api.openai.com/v1/responses";
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 45;
const MISSING_CODEX_AUTH_MSG: &str =
    "OpenAI Codex auth profile not found. Run `prx auth login --provider openai-codex`.";

pub(super) fn default_openprx_dir() -> PathBuf {
    crate::config::default_openprx_dir().unwrap_or_else(|| PathBuf::from(".openprx"))
}

fn clamp_idle_timeout(configured_secs: Option<u64>) -> Duration {
    Duration::from_secs(configured_secs.unwrap_or(DEFAULT_IDLE_TIMEOUT_SECS).max(1))
}

/// OpenAI Codex provider using Sign in with ChatGPT OAuth tokens over `/v1/responses`.
pub struct OpenAiCodexProvider {
    auth_service: AuthService,
    profile_selector: Option<String>,
    http_client: Client,
    idle_timeout: Duration,
    configured_effort: Option<String>,
    #[cfg(test)]
    test_endpoint_override: Option<String>,
}

impl OpenAiCodexProvider {
    pub fn new(options: &ProviderRuntimeOptions) -> Self {
        let state_root = options.openprx_dir.clone().unwrap_or_else(default_openprx_dir);
        let auth_service = AuthService::new(&state_root, options.secrets_encrypt);
        let http_client = crate::providers::liveness::apply_client_policy(
            Client::builder()
                .user_agent(crate::PRX_USER_AGENT)
                .connect_timeout(Duration::from_secs(10)),
        )
        .build()
        .unwrap_or_else(|_| crate::prx_http_client());

        Self {
            auth_service,
            profile_selector: options.auth_profile_override.clone(),
            http_client,
            idle_timeout: clamp_idle_timeout(options.codex_stream_idle_timeout_secs),
            configured_effort: options.codex_reasoning_effort.clone(),
            #[cfg(test)]
            test_endpoint_override: None,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_responses_url_for_test(mut self, url: impl Into<String>) -> Self {
        self.test_endpoint_override = Some(url.into());
        self
    }

    #[cfg(not(test))]
    const fn target_responses_url(&self) -> &'static str {
        RESPONSES_API_URL
    }

    #[cfg(test)]
    fn target_responses_url(&self) -> &str {
        self.test_endpoint_override.as_deref().unwrap_or(RESPONSES_API_URL)
    }

    async fn resolve_bearer_token(&self) -> anyhow::Result<String> {
        self.auth_service
            .get_valid_openai_access_token(self.profile_selector.as_deref())
            .await?
            .ok_or_else(|| anyhow::anyhow!(MISSING_CODEX_AUTH_MSG))
    }

    async fn execute_buffered_responses(
        &self,
        input: Vec<ResponsesInputItem>,
        instructions: String,
        model: &str,
        tools: Option<Vec<Value>>,
    ) -> anyhow::Result<(ResponsesResponse, BufferedResponsesMeta)> {
        let bearer = self.resolve_bearer_token().await?;
        let clean_model = bare_model_name(model);
        let (text_opts, reasoning_opts) = request_options(clean_model, self.configured_effort.clone());

        let req_payload = ResponsesRequest {
            model: clean_model.to_string(),
            input,
            instructions,
            store: false,
            stream: true,
            text: text_opts,
            reasoning: reasoning_opts,
            include: vec!["reasoning.encrypted_content".to_string()],
            tool_choice: "auto".to_string(),
            parallel_tool_calls: true,
            tools,
        };

        let parameterized = crate::providers::parameter_wire::request(
            "openai-codex",
            crate::providers::parameter_wire::Format::Responses,
            &req_payload.model,
            &req_payload,
        );

        let http_resp = self
            .http_client
            .post(self.target_responses_url())
            .header("Authorization", format!("Bearer {bearer}"))
            .header("accept", "text/event-stream")
            .header("accept-encoding", "identity")
            .header("Content-Type", "application/json")
            .json(&parameterized)
            .send()
            .await?;

        if !http_resp.status().is_success() {
            return Err(crate::providers::api_error("OpenAI Codex", http_resp).await);
        }

        decode_responses_body_with_meta(http_resp, self.idle_timeout).await
    }

    async fn execute_text_responses(
        &self,
        input: Vec<ResponsesInputItem>,
        instructions: String,
        model: &str,
    ) -> anyhow::Result<String> {
        let (decoded, _) = self
            .execute_buffered_responses(input, instructions, model, None)
            .await?;
        extract_responses_text(&decoded).ok_or_else(|| anyhow::anyhow!("No response from OpenAI Codex"))
    }

    fn spawn_streaming_responses(
        &self,
        input: Vec<ResponsesInputItem>,
        instructions: String,
        model: &str,
        tools: Option<Vec<Value>>,
        reverse_names: HashMap<String, String>,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let auth_service = self.auth_service.clone();
        let selector = self.profile_selector.clone();
        let client = self.http_client.clone();
        let idle_timeout = self.idle_timeout;
        let configured_effort = self.configured_effort.clone();
        let endpoint_url = self.target_responses_url().to_string();
        let requested_model = model.to_string();
        let estimate_tokens = options.count_tokens;

        let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(100);
        crate::providers::parameter_capture::spawn(async move {
            let bearer = match auth_service.get_valid_openai_access_token(selector.as_deref()).await {
                Ok(Some(tok)) => tok,
                Ok(None) => {
                    let _ = tx
                        .send(Err(StreamError::Provider(MISSING_CODEX_AUTH_MSG.to_string())))
                        .await;
                    return;
                }
                Err(err) => {
                    let _ = tx.send(Err(StreamError::Provider(err.to_string()))).await;
                    return;
                }
            };

            let clean_model = bare_model_name(&requested_model);
            let (text_opts, reasoning_opts) = request_options(clean_model, configured_effort);
            let req_payload = ResponsesRequest {
                model: clean_model.to_string(),
                input,
                instructions,
                store: false,
                stream: true,
                text: text_opts,
                reasoning: reasoning_opts,
                include: vec!["reasoning.encrypted_content".to_string()],
                tool_choice: "auto".to_string(),
                parallel_tool_calls: true,
                tools,
            };

            let req_builder = client
                .post(&endpoint_url)
                .header("Authorization", format!("Bearer {bearer}"))
                .header("accept", "text/event-stream")
                .header("accept-encoding", "identity")
                .header("Content-Type", "application/json")
                .json(&crate::providers::parameter_wire::request(
                    "openai-codex",
                    crate::providers::parameter_wire::Format::Responses,
                    &req_payload.model,
                    &req_payload,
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
                    .send(Err(crate::providers::stream_api_error("OpenAI Codex", http_resp).await))
                    .await;
                return;
            }

            let mut inner_stream = responses_stream_to_chunks(http_resp, idle_timeout, estimate_tokens, reverse_names);
            while let Some(item) = inner_stream.next().await {
                if tx.send(item).await.is_err() {
                    break;
                }
            }
        });

        stream::unfold(rx, |mut receiver| async move {
            receiver.recv().await.map(|item| (item, receiver))
        })
        .boxed()
    }
}

#[async_trait]
impl Provider for OpenAiCodexProvider {
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            native_tool_calling: true,
            vision: true,
        }
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        let input = build_single_user_responses_input(message);
        self.execute_text_responses(input, resolve_instructions(system_prompt), model)
            .await
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<String> {
        let (instructions, input) = build_responses_input(messages);
        self.execute_text_responses(input, instructions, model).await
    }

    async fn chat(
        &self,
        request: ProviderChatRequest<'_>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<ProviderChatResponse> {
        Ok(self.chat_traced(request, model, temperature).await?.response)
    }

    async fn chat_traced(
        &self,
        request: ProviderChatRequest<'_>,
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<ChatTrace> {
        let started_at = chrono::Utc::now();
        let (instructions, input) = build_responses_input(request.messages);
        let (tools, reverse_names) =
            sanitize_codex_tools(lower_codex_tools(self.tool_schema_dialect(), request.tools)?)?;
        let (decoded, meta) = self
            .execute_buffered_responses(input, instructions, model, tools)
            .await?;
        let text = extract_responses_text(&decoded);
        let tool_calls = extract_tool_calls(&decoded, &reverse_names);
        let tokens_used = meta.usage.unwrap_or_else(|| {
            let chars = text.as_deref().map_or(0, |s| s.chars().count());
            ProviderUsageAccumulator::new().finish_or_estimate_completion_chars(chars)
        });
        let finished_at = chrono::Utc::now();

        Ok(ChatTrace {
            response: ProviderChatResponse {
                text,
                tool_calls,
                reasoning_content: None,
            },
            attempts: vec![ProviderAttempt {
                seq: 1,
                provider: "openai-codex".to_string(),
                model: model.to_string(),
                started_at,
                finished_at,
                status: AttemptStatus::Success,
                error_class: None,
                error_message: None,
                provider_response_id: meta.response_id,
            }],
            final_provider: "openai-codex".to_string(),
            final_model: model.to_string(),
            served_member: None,
            tokens_used,
        })
    }

    async fn chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        model: &str,
        _temperature: f64,
    ) -> anyhow::Result<ProviderChatResponse> {
        let (instructions, input) = build_responses_input(messages);
        let validated = if tools.is_empty() {
            None
        } else {
            Some(
                tools
                    .iter()
                    .cloned()
                    .map(validate_raw_function_tool)
                    .collect::<anyhow::Result<Vec<_>>>()?,
            )
        };
        let (clean_tools, reverse_names) = sanitize_codex_tools(validated)?;
        let (decoded, _) = self
            .execute_buffered_responses(input, instructions, model, clean_tools)
            .await?;

        Ok(ProviderChatResponse {
            text: extract_responses_text(&decoded),
            tool_calls: extract_tool_calls(&decoded, &reverse_names),
            reasoning_content: None,
        })
    }

    fn stream_chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        _temperature: f64,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let (instructions, input) = build_responses_input(messages);
        let (clean_tools, reverse_names) = match lower_codex_tools(self.tool_schema_dialect(), options.tools.as_deref())
            .and_then(sanitize_codex_tools)
        {
            Ok(pair) => pair,
            Err(err) => {
                let reason = err.to_string();
                return stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };
        self.spawn_streaming_responses(input, instructions, model, clean_tools, reverse_names, options)
    }

    fn stream_chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        _temperature: f64,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let input = build_single_user_responses_input(message);
        self.spawn_streaming_responses(
            input,
            resolve_instructions(system_prompt),
            model,
            None,
            HashMap::new(),
            options,
        )
    }
}
