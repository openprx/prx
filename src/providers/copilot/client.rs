//! GitHub Copilot adapter implementation with disabled VS Code OAuth login policy.

use crate::providers::traits::{
    ChatMessage, ChatRequest as ProviderChatRequest, ChatResponse as ProviderChatResponse, Provider,
    ProviderCapabilities, StreamChunk, StreamError, StreamOptions, StreamResult, ToolCall as ProviderToolCall,
};
use crate::tools::ToolSpec;
use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

pub(super) const STATIC_ACCEPT_HEADERS: [(&str, &str); 1] = [("Accept", "application/json")];

#[derive(Debug, Serialize)]
pub(super) struct CompletionWireRequest {
    pub(super) model: String,
    pub(super) messages: Vec<CompletionWireMessage>,
    pub(super) temperature: f64,
    pub(super) stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tools: Option<Vec<WireToolDefinition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_choice: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct CompletionWireMessage {
    pub(super) role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tool_calls: Option<Vec<WireToolCall>>,
}

#[derive(Debug, Serialize)]
pub(super) struct WireToolDefinition {
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) function: WireFunctionDefinition,
}

#[derive(Debug, Serialize)]
pub(super) struct WireFunctionDefinition {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) parameters: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct WireToolCall {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) id: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub(super) kind: Option<String>,
    pub(super) function: WireFunctionInvocation,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct WireFunctionInvocation {
    pub(super) name: String,
    pub(super) arguments: String,
}

#[derive(Debug, Deserialize)]
struct CompletionWireResponse {
    #[serde(default)]
    choices: Vec<CompletionChoice>,
}

#[derive(Debug, Deserialize)]
struct CompletionChoice {
    message: CompletionReplyMessage,
}

#[derive(Debug, Deserialize)]
struct CompletionReplyMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<WireToolCall>>,
}

/// GitHub Copilot provider adapter.
///
/// Login via VS Code's OAuth client and private Copilot token exchange is disabled
/// per repository terms policy; any pre-existing token cache directory is preserved
/// on disk without reading or transmitting stored credentials.
pub struct CopilotProvider {
    pub(super) github_token: Option<String>,
    pub(super) refresh_gate: Arc<Mutex<Option<()>>>,
    pub(super) cache_dir: PathBuf,
}

impl CopilotProvider {
    pub fn new(github_token: Option<&str>) -> Self {
        let cache_dir = resolve_copilot_cache_dir();
        ensure_private_cache_dir(&cache_dir);

        Self {
            github_token: github_token.filter(|raw| !raw.is_empty()).map(str::to_owned),
            refresh_gate: Arc::new(Mutex::new(None)),
            cache_dir,
        }
    }

    fn duplicate_handle(&self) -> Self {
        Self {
            github_token: self.github_token.clone(),
            refresh_gate: Arc::clone(&self.refresh_gate),
            cache_dir: self.cache_dir.clone(),
        }
    }

    fn build_http_client(&self) -> Client {
        match crate::config::build_runtime_proxy_client_with_connect_timeout("provider.copilot", 10) {
            Ok(client) => client,
            Err(err) => {
                tracing::error!("proxy client setup failed for provider.copilot, falling back to direct client: {err}");
                crate::prx_http_client()
            }
        }
    }

    /// Copilot OAuth login is retired; cached credentials are never read or sent.
    fn resolve_session_endpoint(&self) -> anyhow::Result<(String, String)> {
        let _ = (&self.github_token, &self.cache_dir, &self.refresh_gate);
        anyhow::bail!("{}", crate::auth::terms::COPILOT_LOGIN_DISABLED)
    }

    fn lower_tool_specs(&self, tools: Option<&[ToolSpec]>) -> anyhow::Result<Option<Vec<WireToolDefinition>>> {
        let Some(specs) = tools else {
            return Ok(None);
        };
        let schema_dialect = self.tool_schema_dialect();
        let mut out = Vec::with_capacity(specs.len());
        for spec in specs {
            let lowered = schema_dialect
                .wire_schema(&spec.name, &spec.parameters)
                .map_err(|err| crate::providers::ProviderCapabilityError {
                    provider: "copilot".to_string(),
                    capability: "tool_schema_dialect".to_string(),
                    message: err.to_string(),
                })?;
            out.push(WireToolDefinition {
                kind: "function",
                function: WireFunctionDefinition {
                    name: spec.name.clone(),
                    description: spec.description.clone(),
                    parameters: lowered.into_owned(),
                },
            });
        }
        Ok(Some(out))
    }

    pub(super) fn map_history_messages(history: &[ChatMessage]) -> Vec<CompletionWireMessage> {
        history.iter().map(encode_single_message).collect()
    }

    async fn execute_completion(
        &self,
        wire_messages: Vec<CompletionWireMessage>,
        tools: Option<&[ToolSpec]>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<ProviderChatResponse> {
        let lowered_tools = self.lower_tool_specs(tools)?;
        let (bearer_token, base_endpoint) = self.resolve_session_endpoint()?;
        let target_url = format!("{}/chat/completions", base_endpoint.trim_end_matches('/'));

        let payload = CompletionWireRequest {
            model: model.to_string(),
            messages: wire_messages,
            temperature,
            stream: false,
            tool_choice: lowered_tools.as_ref().map(|_| "auto".to_string()),
            tools: lowered_tools,
        };

        let mut builder = self
            .build_http_client()
            .post(&target_url)
            .header("Authorization", format!("Bearer {bearer_token}"))
            .json(&payload);

        for (header_name, header_val) in &STATIC_ACCEPT_HEADERS {
            builder = builder.header(*header_name, *header_val);
        }

        let http_resp = builder.send().await?;
        if !http_resp.status().is_success() {
            return Err(crate::providers::api_error("GitHub Copilot", http_resp).await);
        }

        let decoded: CompletionWireResponse = http_resp.json().await?;
        let first_choice = decoded
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| anyhow::anyhow!("No response from GitHub Copilot"))?;

        let parsed_calls = first_choice
            .message
            .tool_calls
            .unwrap_or_default()
            .into_iter()
            .map(|call| ProviderToolCall {
                id: call.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                name: call.function.name,
                arguments: call.function.arguments,
            })
            .collect();

        Ok(ProviderChatResponse {
            text: first_choice.message.content,
            tool_calls: parsed_calls,
            reasoning_content: None,
        })
    }
}

fn resolve_copilot_cache_dir() -> PathBuf {
    if let Some(cfg_root) = crate::config::platform_config_dir() {
        return cfg_root.join("copilot");
    }
    let account = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".to_string());
    std::env::temp_dir().join(format!("openprx-copilot-{account}"))
}

fn ensure_private_cache_dir(dir: &PathBuf) {
    if let Err(err) = std::fs::create_dir_all(dir) {
        tracing::warn!("Unable to initialize Copilot directory {:?}: {err}", dir);
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(err) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
            tracing::warn!("Unable to restrict permissions on Copilot directory {:?}: {err}", dir);
        }
    }
}

fn encode_single_message(item: &ChatMessage) -> CompletionWireMessage {
    if item.role == "assistant"
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&item.content)
        && let Some(raw_calls) = parsed.get("tool_calls")
        && let Ok(typed_calls) = serde_json::from_value::<Vec<ProviderToolCall>>(raw_calls.clone())
    {
        let mapped_calls = typed_calls
            .into_iter()
            .map(|tc| WireToolCall {
                id: Some(tc.id),
                kind: Some("function".to_string()),
                function: WireFunctionInvocation {
                    name: tc.name,
                    arguments: tc.arguments,
                },
            })
            .collect();
        let prose = parsed
            .get("content")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        return CompletionWireMessage {
            role: "assistant".to_string(),
            content: prose,
            tool_call_id: None,
            tool_calls: Some(mapped_calls),
        };
    }

    if item.role == "tool"
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&item.content)
    {
        let call_id = parsed
            .get("tool_call_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let body = parsed
            .get("content")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        return CompletionWireMessage {
            role: "tool".to_string(),
            content: body,
            tool_call_id: call_id,
            tool_calls: None,
        };
    }

    CompletionWireMessage {
        role: item.role.clone(),
        content: Some(item.content.clone()),
        tool_call_id: None,
        tool_calls: None,
    }
}

#[async_trait]
impl Provider for CopilotProvider {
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
        let mut wire_messages = Vec::with_capacity(2);
        if let Some(sys_text) = system_prompt {
            wire_messages.push(CompletionWireMessage {
                role: "system".to_string(),
                content: Some(sys_text.to_string()),
                tool_call_id: None,
                tool_calls: None,
            });
        }
        wire_messages.push(CompletionWireMessage {
            role: "user".to_string(),
            content: Some(message.to_string()),
            tool_call_id: None,
            tool_calls: None,
        });

        let reply = self.execute_completion(wire_messages, None, model, temperature).await?;
        Ok(reply.text.unwrap_or_default())
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let wire_messages = Self::map_history_messages(messages);
        let reply = self.execute_completion(wire_messages, None, model, temperature).await?;
        Ok(reply.text.unwrap_or_default())
    }

    async fn chat(
        &self,
        request: ProviderChatRequest<'_>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<ProviderChatResponse> {
        let wire_messages = Self::map_history_messages(request.messages);
        self.execute_completion(wire_messages, request.tools, model, temperature)
            .await
    }

    fn stream_chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let wire_messages = Self::map_history_messages(messages);
        let lowered_tools = match self.lower_tool_specs(options.tools.as_deref()) {
            Ok(defs) => defs,
            Err(err) => {
                let reason = err.to_string();
                return stream::once(async move { Err(StreamError::Provider(reason)) }).boxed();
            }
        };

        let payload = CompletionWireRequest {
            model: model.to_string(),
            messages: wire_messages,
            temperature,
            stream: true,
            tool_choice: lowered_tools.as_ref().map(|_| "auto".to_string()),
            tools: lowered_tools,
        };
        let estimate_tokens = options.count_tokens;
        let handle = self.duplicate_handle();

        let (tx, rx) = tokio::sync::mpsc::channel::<StreamResult<StreamChunk>>(100);
        crate::providers::compatible::spawn_until_closed(tx.clone(), async move {
            let (bearer_token, base_endpoint) = match handle.resolve_session_endpoint() {
                Ok(pair) => pair,
                Err(err) => {
                    let _ = tx.send(Err(StreamError::Provider(err.to_string()))).await;
                    return;
                }
            };

            let target_url = format!("{}/chat/completions", base_endpoint.trim_end_matches('/'));
            let mut builder = handle
                .build_http_client()
                .post(&target_url)
                .header("Authorization", format!("Bearer {bearer_token}"))
                .header("Accept", "text/event-stream")
                .json(&payload);

            for (header_name, header_val) in &STATIC_ACCEPT_HEADERS {
                builder = builder.header(*header_name, *header_val);
            }

            let http_resp = match crate::providers::liveness::CallStart::now()
                .send("GitHub Copilot", builder)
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
                    .send(Err(
                        crate::providers::stream_api_error("GitHub Copilot", http_resp).await
                    ))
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
        if let Some(sys_text) = system_prompt {
            history.push(ChatMessage::system(sys_text));
        }
        history.push(ChatMessage::user(message));
        self.stream_chat_with_history(&history, model, temperature, options)
    }

    async fn warmup(&self) -> anyhow::Result<()> {
        let _ = self.resolve_session_endpoint()?;
        Ok(())
    }
}
