//! AWS Bedrock `Provider` implementation over SigV4 Converse and ConverseStream.

use super::eventstream::{BedrockStreamState, handle_bedrock_stream_message, try_parse_eventstream_message};
use super::sigv4::{AwsCredentials, RUNTIME_HOST_PREFIX, build_authorization_header};
use super::wire::{
    CONVERSE_DEFAULT_MAX_TOKENS, CachePoint, CachePointWrapper, ContentBlock, ConverseMessage, ConverseRequest,
    ConverseResponse, InferenceConfig, SystemBlock, TextBlock, assemble_converse_request,
    extract_converse_chat_response, parse_bedrock_usage, system_qualifies_for_cache,
};
#[cfg(test)]
use super::wire::{ToolConfig, history_qualifies_for_cache, lower_tools_for_converse, split_history_for_converse};
use crate::llm::route_decision::{AttemptStatus, ProviderAttempt, ProviderUsageAccumulator, TokenUsage};
use crate::providers::traits::{
    ChatMessage, ChatRequest as ProviderChatRequest, ChatResponse as ProviderChatResponse, ChatTrace, Provider,
    ProviderCapabilities, StreamChunk, StreamError, StreamOptions, StreamResult, ToolsPayload,
    response_id_from_headers,
};
use crate::tools::ToolSpec;
use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use reqwest::Client;

/// AWS Bedrock Converse / ConverseStream provider signed manually with SigV4.
pub struct BedrockProvider {
    pub(super) credentials: Option<AwsCredentials>,
}

impl Default for BedrockProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl BedrockProvider {
    pub fn new() -> Self {
        Self {
            credentials: AwsCredentials::resolve(),
        }
    }

    fn build_http_client(&self) -> Client {
        match crate::config::build_runtime_proxy_client_with_connect_timeout("provider.bedrock", 10) {
            Ok(client) => client,
            Err(err) => {
                tracing::error!("proxy client setup failed for provider.bedrock, falling back to direct client: {err}");
                crate::prx_http_client()
            }
        }
    }

    fn sigv4_encode_model_segment(model_id: &str) -> String {
        model_id.replace(':', "%3A")
    }

    pub(super) fn endpoint_url(region: &str, model_id: &str) -> String {
        format!("https://{RUNTIME_HOST_PREFIX}.{region}.amazonaws.com/model/{model_id}/converse")
    }

    pub(super) fn stream_endpoint_url(region: &str, model_id: &str) -> String {
        format!("https://{RUNTIME_HOST_PREFIX}.{region}.amazonaws.com/model/{model_id}/converse-stream")
    }

    pub(super) fn canonical_uri(model_id: &str) -> String {
        format!("/model/{}/converse", Self::sigv4_encode_model_segment(model_id))
    }

    pub(super) fn stream_canonical_uri(model_id: &str) -> String {
        format!("/model/{}/converse-stream", Self::sigv4_encode_model_segment(model_id))
    }

    pub(super) const fn should_cache_system(text: &str) -> bool {
        system_qualifies_for_cache(text)
    }

    #[cfg(test)]
    pub(super) fn should_cache_conversation(messages: &[ChatMessage]) -> bool {
        history_qualifies_for_cache(messages)
    }

    #[cfg(test)]
    pub(super) fn convert_messages(messages: &[ChatMessage]) -> (Option<Vec<SystemBlock>>, Vec<ConverseMessage>) {
        split_history_for_converse(messages)
    }

    #[cfg(test)]
    pub(super) fn convert_tools_to_converse(&self, tools: Option<&[ToolSpec]>) -> anyhow::Result<Option<ToolConfig>> {
        lower_tools_for_converse(self.tool_schema_dialect(), tools)
    }

    pub(super) fn parse_converse_response(response: ConverseResponse) -> ProviderChatResponse {
        extract_converse_chat_response(response)
    }

    fn ensure_credentials(&self) -> anyhow::Result<&AwsCredentials> {
        self.credentials.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "AWS Bedrock credentials not found. Configure AWS_ACCESS_KEY_ID and \
                 AWS_SECRET_ACCESS_KEY environment variables or ~/.aws/credentials."
            )
        })
    }

    fn serialize_parameterized_body(model: &str, body: &ConverseRequest) -> anyhow::Result<Vec<u8>> {
        let wrapped = crate::providers::parameter_wire::request(
            "bedrock",
            crate::providers::parameter_wire::Format::Bedrock,
            model,
            body,
        )
        .with_default_output_limit();
        Ok(serde_json::to_vec(&wrapped)?)
    }

    fn sign_post_request(
        client: &Client,
        creds: &AwsCredentials,
        target_url: &str,
        canonical_path: &str,
        accept_header: Option<&str>,
        payload: Vec<u8>,
    ) -> anyhow::Result<reqwest::RequestBuilder> {
        let timestamp = chrono::Utc::now();
        let amz_date = timestamp.format("%Y%m%dT%H%M%SZ").to_string();
        let host = creds.host();

        let mut signed_headers = vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("host".to_string(), host),
            ("x-amz-date".to_string(), amz_date.clone()),
        ];
        if let Some(ref token) = creds.session_token {
            signed_headers.push(("x-amz-security-token".to_string(), token.clone()));
        }
        signed_headers.sort_by(|lhs, rhs| lhs.0.cmp(&rhs.0));

        let auth_header =
            build_authorization_header(creds, "POST", canonical_path, "", &signed_headers, &payload, &timestamp)?;

        let mut builder = client
            .post(target_url)
            .header("content-type", "application/json")
            .header("x-amz-date", &amz_date)
            .header("authorization", &auth_header);

        if let Some(accept) = accept_header {
            builder = builder.header("accept", accept);
        }
        if let Some(ref token) = creds.session_token {
            builder = builder.header("x-amz-security-token", token);
        }

        Ok(builder.body(payload))
    }

    async fn dispatch_converse(
        &self,
        creds: &AwsCredentials,
        model: &str,
        body: &ConverseRequest,
    ) -> anyhow::Result<(ConverseResponse, Option<String>)> {
        let payload = Self::serialize_parameterized_body(model, body)?;
        let url = Self::endpoint_url(&creds.region, model);
        let canonical_path = Self::canonical_uri(model);
        let client = self.build_http_client();

        let http_resp = Self::sign_post_request(&client, creds, &url, &canonical_path, None, payload)?
            .send()
            .await?;

        if !http_resp.status().is_success() {
            return Err(crate::providers::api_error("Bedrock", http_resp).await);
        }

        let resp_id = response_id_from_headers(http_resp.headers());
        let decoded: ConverseResponse = http_resp.json().await?;
        Ok((decoded, resp_id))
    }

    async fn dispatch_converse_stream(
        client: Client,
        creds: AwsCredentials,
        model: String,
        body: ConverseRequest,
    ) -> anyhow::Result<reqwest::Response> {
        let payload = Self::serialize_parameterized_body(&model, &body)?;
        let url = Self::stream_endpoint_url(&creds.region, &model);
        let canonical_path = Self::stream_canonical_uri(&model);

        let http_resp = Self::sign_post_request(
            &client,
            &creds,
            &url,
            &canonical_path,
            Some("application/vnd.amazon.eventstream"),
            payload,
        )?
        .send()
        .await?;

        Ok(http_resp)
    }

    fn finish_usage(reported: Option<TokenUsage>, response_text: Option<&str>) -> TokenUsage {
        reported.unwrap_or_else(|| {
            let chars = response_text.map_or(0, |s| s.chars().count());
            ProviderUsageAccumulator::new().finish_or_estimate_completion_chars(chars)
        })
    }
}

#[async_trait]
impl Provider for BedrockProvider {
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

    fn convert_tools(&self, tools: &[ToolSpec]) -> anyhow::Result<ToolsPayload> {
        let schema_dialect = self.tool_schema_dialect();
        let mut out = Vec::with_capacity(tools.len());
        for spec in tools {
            let lowered = schema_dialect
                .wire_schema(&spec.name, &spec.parameters)
                .map_err(|err| crate::providers::ProviderCapabilityError {
                    provider: "bedrock".to_string(),
                    capability: "tool_schema_dialect".to_string(),
                    message: err.to_string(),
                })?;
            out.push(serde_json::json!({
                "toolSpec": {
                    "name": spec.name,
                    "description": spec.description,
                    "inputSchema": { "json": lowered }
                }
            }));
        }
        Ok(ToolsPayload::Anthropic { tools: out })
    }

    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let creds = self.ensure_credentials()?;
        let system = system_prompt.map(|prompt| {
            let mut sys_blocks = vec![SystemBlock::Text(TextBlock {
                text: prompt.to_string(),
            })];
            if Self::should_cache_system(prompt) {
                sys_blocks.push(SystemBlock::CachePoint(CachePointWrapper {
                    cache_point: CachePoint::default_cache(),
                }));
            }
            sys_blocks
        });

        let body = ConverseRequest {
            system,
            messages: vec![ConverseMessage {
                role: "user".to_string(),
                content: vec![ContentBlock::Text(TextBlock {
                    text: message.to_string(),
                })],
            }],
            inference_config: Some(InferenceConfig {
                max_tokens: CONVERSE_DEFAULT_MAX_TOKENS,
                temperature,
            }),
            tool_config: None,
        };

        let (wire, _) = self.dispatch_converse(creds, model, &body).await?;
        Self::parse_converse_response(wire)
            .text
            .ok_or_else(|| anyhow::anyhow!("No response from Bedrock"))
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
        temperature: f64,
    ) -> anyhow::Result<ChatTrace> {
        let started_at = chrono::Utc::now();
        let body = assemble_converse_request(self.tool_schema_dialect(), request.messages, request.tools, temperature)?;
        let creds = self.ensure_credentials()?;
        let (wire, provider_response_id) = self.dispatch_converse(creds, model, &body).await?;
        let reported_usage = parse_bedrock_usage(wire.usage.as_ref());
        let parsed = Self::parse_converse_response(wire);
        let tokens_used = Self::finish_usage(reported_usage, parsed.text.as_deref());
        let finished_at = chrono::Utc::now();

        Ok(ChatTrace {
            response: parsed,
            attempts: vec![ProviderAttempt {
                seq: 1,
                provider: "bedrock".to_string(),
                model: model.to_string(),
                started_at,
                finished_at,
                status: AttemptStatus::Success,
                error_class: None,
                error_message: None,
                provider_response_id,
            }],
            final_provider: "bedrock".to_string(),
            final_model: model.to_string(),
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
        let body = match assemble_converse_request(
            self.tool_schema_dialect(),
            messages,
            options.tools.as_deref(),
            temperature,
        ) {
            Ok(req) => req,
            Err(err) => {
                let reason = err.to_string();
                return stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };

        let creds = match self.ensure_credentials() {
            Ok(found) => found.clone(),
            Err(err) => {
                let reason = err.to_string();
                return stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };

        let client = self.build_http_client();
        let target_model = model.to_string();
        let estimate_tokens = options.count_tokens;

        let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(100);
        crate::providers::parameter_capture::spawn(async move {
            let http_resp = match crate::providers::liveness::CallStart::now()
                .headers(
                    "Bedrock",
                    Self::dispatch_converse_stream(client, creds, target_model, body),
                )
                .await
                .and_then(|sent| sent.map_err(|err| StreamError::Provider(err.to_string())))
            {
                Ok(resp) => resp,
                Err(err) => {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
            };

            if !http_resp.status().is_success() {
                let _ = tx
                    .send(Err(crate::providers::stream_api_error("Bedrock", http_resp).await))
                    .await;
                return;
            }

            let resp_id = response_id_from_headers(http_resp.headers());
            let mut byte_stream =
                crate::providers::liveness::watch(http_resp, "Bedrock", crate::providers::liveness::Framing::Opaque);
            let mut pending_bytes = Vec::<u8>::new();
            let mut state = BedrockStreamState::default();

            while let Some(next_item) = tokio::select! {
                () = tx.closed() => return,
                chunk = byte_stream.next() => chunk,
            } {
                let chunk_bytes = match next_item {
                    Ok(raw) => raw,
                    Err(err) => {
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                };
                pending_bytes.extend_from_slice(&chunk_bytes);

                loop {
                    let frame = match try_parse_eventstream_message(&pending_bytes) {
                        Ok(Some(decoded)) => decoded,
                        Ok(None) => break,
                        Err(err) => {
                            let _ = tx.send(Err(StreamError::InvalidSse(err.to_string()))).await;
                            return;
                        }
                    };
                    pending_bytes.drain(..frame.consumed);
                    if handle_bedrock_stream_message(frame.message, &mut state, &tx, estimate_tokens).await {
                        return;
                    }
                }
            }

            for pending_call in state.drain_unclosed_tools() {
                if tx
                    .send(Ok(StreamChunk::tool_call_chunk(vec![pending_call])))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            let _ = tx
                .send(Ok(StreamChunk::final_chunk().with_provider_response_id(resp_id)))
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
        if let Some(sys_text) = system_prompt {
            history.push(ChatMessage::system(sys_text));
        }
        history.push(ChatMessage::user(message));
        self.stream_chat_with_history(&history, model, temperature, options)
    }

    async fn warmup(&self) -> anyhow::Result<()> {
        if let Some(ref creds) = self.credentials {
            let probe_url = format!("https://{RUNTIME_HOST_PREFIX}.{}.amazonaws.com/", creds.region);
            let _ = self.build_http_client().get(&probe_url).send().await;
        }
        Ok(())
    }
}
