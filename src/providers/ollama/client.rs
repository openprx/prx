//! HTTP transport, context-window resolution, and [`Provider`] implementation for Ollama.

use super::wire::{
    NdjsonStreamFrame, SyncChatReply, WireChatPayload, WireRuntimeOptions, WireTurnMessage, encode_history,
    estimate_response_tokens, into_flat_reply_text, into_stream_tool_chunks, into_structured_chat_response,
    reported_usage_from_counts, split_user_media,
};
use crate::llm::route_decision::{AttemptStatus, ProviderAttempt, TokenUsage};
use crate::providers::traits::{
    ChatMessage, ChatRequest, ChatResponse, ChatTrace, Provider, ProviderCapabilities, ProviderCapabilityError,
    StreamChunk, StreamError, StreamOptions, StreamResult,
};
use crate::providers::utf8_stream::SseTextDecoder;
use crate::tools::ToolSpec;
use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use reqwest::Client;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

pub(super) const STREAM_DECODER_LABEL: &str = "Ollama";
const DEFAULT_LOCAL_ENDPOINT: &str = "http://localhost:11434";
const FALLBACK_CONTEXT_TOKENS: usize = 8_192;
const HARD_CONTEXT_CAP_TOKENS: usize = 65_536;
const ROUTER_SENTINEL_CONTEXT: usize = 1_000_000;
const CONNECT_TIMEOUT_SECS: u64 = 10;
const STREAM_CHANNEL_CAPACITY: usize = 100;

/// Adapter for local and hosted Ollama `/api/chat` servers.
pub struct OllamaProvider {
    pub(super) endpoint_base: String,
    pub(super) bearer_token: Option<String>,
    pub(super) think_flag: Option<bool>,
    pub(super) configured_num_ctx: Option<usize>,
    pub(super) per_model_ctx: HashMap<String, usize>,
    pub(super) error_read_bound: Duration,
}

impl OllamaProvider {
    /// Construct an Ollama adapter targeting `base_url` (or `http://localhost:11434` when `None`).
    pub fn new(base_url: Option<&str>, api_key: Option<&str>) -> Self {
        Self::new_with_reasoning(base_url, api_key, None)
    }

    /// Construct an Ollama adapter with an explicit `think` request toggle.
    pub fn new_with_reasoning(base_url: Option<&str>, api_key: Option<&str>, reasoning_enabled: Option<bool>) -> Self {
        Self::new_with_runtime_options(base_url, api_key, reasoning_enabled, None, Vec::new())
    }

    /// Construct an Ollama adapter with explicit `think`, global `num_ctx`, and per-model context overrides.
    pub fn new_with_runtime_options(
        base_url: Option<&str>,
        api_key: Option<&str>,
        reasoning_enabled: Option<bool>,
        num_ctx: Option<usize>,
        model_num_ctx: Vec<(String, usize)>,
    ) -> Self {
        let endpoint_base = base_url
            .unwrap_or(DEFAULT_LOCAL_ENDPOINT)
            .trim_end_matches('/')
            .to_owned();

        let bearer_token = api_key
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(ToOwned::to_owned);

        let per_model_ctx = model_num_ctx
            .into_iter()
            .filter(|(label, window)| !label.trim().is_empty() && *window > 0 && *window < ROUTER_SENTINEL_CONTEXT)
            .collect();

        Self {
            endpoint_base,
            bearer_token,
            think_flag: reasoning_enabled,
            configured_num_ctx: num_ctx,
            per_model_ctx,
            error_read_bound: super::super::ERROR_BODY_READ_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(super) const fn with_error_body_timeout(mut self, bound: Duration) -> Self {
        self.error_read_bound = bound;
        self
    }

    /// Format a non-2xx Ollama HTTP response after reading its body within `bound`.
    pub(super) async fn format_http_failure(response: reqwest::Response, bound: Duration) -> anyhow::Error {
        let status = response.status();
        let raw_body = super::super::read_error_body_within(response, bound).await;
        let excerpt = super::super::sanitize_api_error(&raw_body);
        tracing::error!(
            status = %status,
            excerpt = %excerpt,
            "Ollama endpoint returned non-success status"
        );
        anyhow::anyhow!(
            "Ollama API error ({status}): {excerpt}. Is Ollama running? (brew install ollama && ollama serve)"
        )
    }

    pub(super) fn targets_loopback(&self) -> bool {
        let Ok(parsed) = reqwest::Url::parse(&self.endpoint_base) else {
            return false;
        };
        let Some(host) = parsed.host_str() else {
            return false;
        };
        let bare = host.trim_matches(['[', ']']);
        matches!(bare, "localhost" | "127.0.0.1" | "::1")
    }

    fn build_http_client() -> Client {
        match crate::config::build_runtime_proxy_client_with_connect_timeout("provider.ollama", CONNECT_TIMEOUT_SECS) {
            Ok(client) => client,
            Err(err) => {
                tracing::error!(error = %err, "proxy client construction failed for provider.ollama; falling back to direct client");
                crate::prx_http_client()
            }
        }
    }

    /// Validate `:cloud` routing rules and decide whether to attach `Authorization: Bearer`.
    pub(super) fn resolve_target(&self, requested_model: &str) -> anyhow::Result<(String, bool)> {
        let (wire_model, wants_cloud) = requested_model
            .strip_suffix(":cloud")
            .map_or_else(|| (requested_model.to_owned(), false), |stem| (stem.to_owned(), true));
        let is_local = self.targets_loopback();

        if wants_cloud && is_local {
            anyhow::bail!(
                "Model '{requested_model}' requested cloud routing, but Ollama endpoint is local. Configure api_url with a remote Ollama endpoint."
            );
        }
        if wants_cloud && self.bearer_token.is_none() {
            anyhow::bail!(
                "Model '{requested_model}' requested cloud routing, but no API key is configured. Set `api_key` in config.toml or run `prx auth paste-token --provider ollama`."
            );
        }

        let attach_bearer = self.bearer_token.is_some() && !is_local;
        Ok((wire_model, attach_bearer))
    }

    pub(super) fn effective_num_ctx(&self, model_id: &str) -> usize {
        let candidate = self
            .configured_num_ctx
            .filter(|explicit| *explicit > 0)
            .or_else(|| self.per_model_ctx.get(model_id).copied())
            .or_else(|| {
                let (_, tail) = model_id.rsplit_once('/')?;
                self.per_model_ctx.get(tail).copied()
            })
            .or_else(|| {
                let tail = model_id.rsplit_once('/').map_or(model_id, |(_, bare)| bare);
                let catalog = super::super::catalog::ReleaseCatalog::embedded_ref().ok()?;
                catalog.model(&super::super::ProviderId::of("ollama"), tail)?;
                let (family, _tag) = tail.split_once(':')?;
                self.per_model_ctx.get(family).copied()
            })
            .unwrap_or(FALLBACK_CONTEXT_TOKENS);

        let clamped = candidate.min(HARD_CONTEXT_CAP_TOKENS);
        tracing::debug!(
            model = model_id,
            candidate_ctx = candidate,
            effective_ctx = clamped,
            cap = HARD_CONTEXT_CAP_TOKENS,
            "resolved Ollama context window"
        );
        clamped
    }

    pub(super) fn assemble_payload(
        &self,
        messages: Vec<WireTurnMessage>,
        wire_model: &str,
        temperature: f64,
        stream: bool,
        tools: Option<&[Value]>,
    ) -> WireChatPayload {
        WireChatPayload {
            model: wire_model.to_owned(),
            messages,
            stream,
            options: WireRuntimeOptions {
                temperature,
                num_ctx: self.effective_num_ctx(wire_model),
            },
            think: self.think_flag,
            tools: tools.map(<[Value]>::to_vec),
        }
    }

    fn lower_tool_specs(&self, specs: Option<&[ToolSpec]>) -> anyhow::Result<Option<Vec<Value>>> {
        let Some(non_empty) = specs.filter(|slice| !slice.is_empty()) else {
            return Ok(None);
        };
        let dialect = self.tool_schema_dialect();
        let mut lowered = Vec::with_capacity(non_empty.len());

        for spec in non_empty {
            let schema = dialect
                .wire_schema(&spec.name, &spec.parameters)
                .map_err(|err| ProviderCapabilityError {
                    provider: "ollama".to_owned(),
                    capability: "tool_schema_dialect".to_owned(),
                    message: err.to_string(),
                })?;
            lowered.push(serde_json::json!({
                "type": "function",
                "function": {
                    "name": spec.name,
                    "description": spec.description,
                    "parameters": schema,
                }
            }));
        }

        Ok(Some(lowered))
    }

    async fn post_chat_sync(
        &self,
        messages: Vec<WireTurnMessage>,
        wire_model: &str,
        temperature: f64,
        attach_bearer: bool,
        tools: Option<&[Value]>,
    ) -> anyhow::Result<SyncChatReply> {
        let payload = self.assemble_payload(messages, wire_model, temperature, false, tools);
        let request_url = format!("{}/api/chat", self.endpoint_base);
        let shown_url = crate::security::redaction::redact_provider_text(&request_url);

        tracing::debug!(
            url = %shown_url,
            model = wire_model,
            turns = payload.messages.len(),
            temperature = temperature,
            think = ?payload.think,
            tools = payload.tools.as_ref().map_or(0, Vec::len),
            "dispatching Ollama synchronous chat request"
        );

        let wrapped_body = super::super::parameter_wire::request(
            "ollama",
            super::super::parameter_wire::Format::Ollama,
            &payload.model,
            &payload,
        );
        let mut builder = Self::build_http_client().post(&request_url).json(&wrapped_body);
        if attach_bearer && let Some(token) = self.bearer_token.as_deref() {
            builder = builder.bearer_auth(token);
        }

        let response = builder.send().await.map_err(reqwest::Error::without_url)?;
        if !response.status().is_success() {
            return Err(Self::format_http_failure(response, self.error_read_bound).await);
        }

        let raw_bytes = response.bytes().await.map_err(reqwest::Error::without_url)?;
        serde_json::from_slice::<SyncChatReply>(&raw_bytes).map_err(|err| {
            let lossy = String::from_utf8_lossy(&raw_bytes);
            let excerpt = super::super::sanitize_api_error(&lossy);
            tracing::error!(error = %err, excerpt = %excerpt, "failed decoding Ollama JSON reply");
            anyhow::anyhow!("Failed to parse Ollama response: {err}")
        })
    }

    async fn execute_metered_chat(
        &self,
        request: ChatRequest<'_>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<(ChatResponse, TokenUsage)> {
        let (wire_model, attach_bearer) = self.resolve_target(model)?;
        let history = encode_history(request.messages);
        let lowered_tools = self.lower_tool_specs(request.tools)?;
        let reply = self
            .post_chat_sync(
                history,
                &wire_model,
                temperature,
                attach_bearer,
                lowered_tools.as_deref(),
            )
            .await?;

        let reported = reported_usage_from_counts(reply.prompt_eval_count.as_ref(), reply.eval_count.as_ref());
        let structured = into_structured_chat_response(reply.message);
        let metering = reported.unwrap_or_else(|| estimate_response_tokens(&structured));
        Ok((structured, metering))
    }
}

#[async_trait]
impl Provider for OllamaProvider {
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
        let (wire_model, attach_bearer) = self.resolve_target(model)?;
        let mut turns = Vec::with_capacity(2);
        if let Some(sys) = system_prompt {
            turns.push(WireTurnMessage::plain("system", Some(sys.to_owned())));
        }
        let (user_text, user_media) = split_user_media(message);
        turns.push(WireTurnMessage::user_with_media(user_text, user_media));

        let reply = self
            .post_chat_sync(turns, &wire_model, temperature, attach_bearer, None)
            .await?;
        Ok(into_flat_reply_text(reply.message))
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let (wire_model, attach_bearer) = self.resolve_target(model)?;
        let turns = encode_history(messages);
        let reply = self
            .post_chat_sync(turns, &wire_model, temperature, attach_bearer, None)
            .await?;
        Ok(into_flat_reply_text(reply.message))
    }

    async fn chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<ChatResponse> {
        let (wire_model, attach_bearer) = self.resolve_target(model)?;
        let turns = encode_history(messages);
        let tool_slice = (!tools.is_empty()).then_some(tools);
        let reply = self
            .post_chat_sync(turns, &wire_model, temperature, attach_bearer, tool_slice)
            .await?;
        Ok(into_structured_chat_response(reply.message))
    }

    async fn chat(&self, request: ChatRequest<'_>, model: &str, temperature: f64) -> anyhow::Result<ChatResponse> {
        let (response, _usage) = self.execute_metered_chat(request, model, temperature).await?;
        Ok(response)
    }

    async fn chat_traced(&self, request: ChatRequest<'_>, model: &str, temperature: f64) -> anyhow::Result<ChatTrace> {
        let started_at = chrono::Utc::now();
        let (response, tokens_used) = self.execute_metered_chat(request, model, temperature).await?;
        let finished_at = chrono::Utc::now();

        Ok(ChatTrace {
            response,
            attempts: vec![ProviderAttempt {
                seq: 1,
                provider: "ollama".to_owned(),
                model: model.to_owned(),
                started_at,
                finished_at,
                status: AttemptStatus::Success,
                error_class: None,
                error_message: None,
                provider_response_id: None,
            }],
            final_provider: "ollama".to_owned(),
            final_model: model.to_owned(),
            served_member: None,
            tokens_used,
        })
    }

    fn stream_chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let (wire_model, attach_bearer) = match self.resolve_target(model) {
            Ok(resolved) => resolved,
            Err(err) => {
                let reason = err.to_string();
                return stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };

        let lowered_tools = match self.lower_tool_specs(options.tools.as_deref()) {
            Ok(lowered) => lowered,
            Err(err) => {
                let reason = err.to_string();
                return stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };

        let payload = self.assemble_payload(
            encode_history(messages),
            &wire_model,
            temperature,
            true,
            lowered_tools.as_deref(),
        );
        let endpoint = format!("{}/api/chat", self.endpoint_base);
        let client = Self::build_http_client();
        let token = self.bearer_token.clone();
        let estimate_tokens = options.count_tokens;

        let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(STREAM_CHANNEL_CAPACITY);

        super::super::parameter_capture::spawn(async move {
            let wire_body = super::super::parameter_wire::request(
                "ollama",
                super::super::parameter_wire::Format::Ollama,
                &payload.model,
                &payload,
            );
            let mut builder = client.post(&endpoint).json(&wire_body);
            if attach_bearer && let Some(secret) = token.as_deref() {
                builder = builder.bearer_auth(secret);
            }

            let response = match builder.send().await {
                Ok(resp) => resp,
                Err(err) => {
                    let _ = tx.send(Err(StreamError::from(err))).await;
                    return;
                }
            };

            if !response.status().is_success() {
                let failure = super::super::stream_api_error(STREAM_DECODER_LABEL, response).await;
                let _ = tx.send(Err(failure)).await;
                return;
            }

            let mut line_buf = String::new();
            let mut decoder = SseTextDecoder::new(STREAM_DECODER_LABEL);
            let mut watched_body =
                super::super::liveness::watch(response, STREAM_DECODER_LABEL, super::super::liveness::Framing::Opaque);

            while let Some(next_chunk) = tokio::select! {
                () = tx.closed() => return,
                frame = watched_body.next() => frame,
            } {
                let raw_bytes = match next_chunk {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                };

                if let Err(decode_err) = decoder.push(&raw_bytes, &mut line_buf) {
                    let _ = tx.send(Err(decode_err)).await;
                    return;
                }

                while let Some(newline_at) = line_buf.find('\n') {
                    let drained: String = line_buf.drain(..=newline_at).collect();
                    let trimmed_line = drained.trim();
                    if trimmed_line.is_empty() {
                        continue;
                    }

                    let frame: NdjsonStreamFrame = match serde_json::from_str(trimmed_line) {
                        Ok(decoded) => decoded,
                        Err(parse_err) => {
                            let _ = tx
                                .send(Err(StreamError::InvalidSse(format!(
                                    "Invalid Ollama stream JSON: {parse_err}"
                                ))))
                                .await;
                            return;
                        }
                    };

                    if let Some(msg) = frame.message {
                        if !msg.content.is_empty() {
                            let mut chunk = StreamChunk::delta(msg.content);
                            if estimate_tokens {
                                chunk = chunk.with_token_estimate();
                            }
                            if tx.send(Ok(chunk)).await.is_err() {
                                return;
                            }
                        }

                        if let Some(thought) = msg.thinking.filter(|s| !s.is_empty()) {
                            let mut chunk = StreamChunk::reasoning_delta(thought);
                            if estimate_tokens {
                                chunk = chunk.with_token_estimate();
                            }
                            if tx.send(Ok(chunk)).await.is_err() {
                                return;
                            }
                        }

                        if !msg.tool_calls.is_empty() {
                            let tool_chunk = StreamChunk::tool_call_chunk(into_stream_tool_chunks(msg.tool_calls));
                            if tx.send(Ok(tool_chunk)).await.is_err() {
                                return;
                            }
                        }
                    }

                    if frame.done {
                        if let Some(usage) =
                            reported_usage_from_counts(frame.prompt_eval_count.as_ref(), frame.eval_count.as_ref())
                            && tx.send(Ok(StreamChunk::usage(usage))).await.is_err()
                        {
                            return;
                        }
                        let _ = tx.send(Ok(StreamChunk::final_chunk())).await;
                        return;
                    }
                }
            }

            if let Err(truncation_err) = decoder.finish() {
                let _ = tx.send(Err(truncation_err)).await;
                return;
            }

            let _ = tx.send(Ok(StreamChunk::final_chunk())).await;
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
