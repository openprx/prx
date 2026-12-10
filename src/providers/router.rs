//! Hint-based multi-model request router and deterministic test-mock provider.

use super::Provider;
use super::traits::{
    ChatMessage, ChatRequest, ChatResponse, ChatTrace, ProviderCapabilities, ProviderRequestMode, StreamChunk,
    StreamError, StreamOptions, StreamResult,
};
use crate::llm::route_decision::{ProviderExecutionOutcome, RouteDecision, validate_user_route_hint};
use async_trait::async_trait as prx_async_trait;
#[cfg(any(test, feature = "test-mock"))]
use futures_util::stream::StreamExt;
use futures_util::stream::{self, BoxStream};
use serde_json::Value as JsonValue;
use std::collections::HashMap;
#[cfg(any(test, feature = "test-mock"))]
use std::path::PathBuf;
#[cfg(any(test, feature = "test-mock"))]
use std::sync::Arc;
#[cfg(any(test, feature = "test-mock"))]
use std::sync::atomic::{AtomicUsize, Ordering};

type BoxedProvider = Box<dyn Provider>;
type TurnSlice<'a> = &'a [ChatMessage];
type JsonSlice<'a> = &'a [JsonValue];
type ReplyOut = anyhow::Result<ChatResponse>;
type ChunkStream = BoxStream<'static, StreamResult<StreamChunk>>;

mod routing_core {
    use super::{BoxedProvider, HashMap};

    type Text = String;

    /// Target `(provider_name, model)` pair associated with a `hint:<name>` route in test fixtures.
    #[cfg(all(test, not(doctest)))]
    #[derive(Clone, Debug)]
    pub struct HintTarget {
        pub provider_name: Text,
        pub model: Text,
    }

    /// Request-level dispatcher routing `hint:<key>` model selectors to dedicated provider chains.
    pub struct HintRouter {
        pub(super) hint_table: HashMap<Text, (usize, Text)>,
        pub(super) refused_hints: HashMap<Text, Text>,
        pub(super) backends: Vec<(Text, BoxedProvider)>,
        pub(super) primary_slot: usize,
        pub(super) _fallback_model: Text,
    }
}

pub use self::routing_core::HintRouter as RouterProvider;
#[cfg(all(test, not(doctest)))]
pub use self::routing_core::HintTarget as Route;

#[cfg(all(test, not(doctest)))]
fn build_test_hint_router(
    backends: Vec<(String, BoxedProvider)>,
    mappings: Vec<(String, Route)>,
    fallback_model: String,
) -> routing_core::HintRouter {
    let mut slot_by_label = HashMap::with_capacity(backends.len());
    for (slot, (label, _)) in backends.iter().enumerate() {
        slot_by_label.entry(label.as_str()).or_insert(slot);
    }

    let mut hint_table = HashMap::new();
    for (hint_key, target) in mappings {
        if let Some(&slot) = slot_by_label.get(target.provider_name.as_str()) {
            hint_table.insert(hint_key, (slot, target.model));
        } else {
            let shown_label = crate::security::redaction::redact_provider_text(&target.provider_name);
            tracing::warn!(hint = %hint_key, provider = %shown_label, "unregistered route provider");
        }
    }

    routing_core::HintRouter {
        hint_table,
        refused_hints: HashMap::new(),
        backends,
        primary_slot: 0,
        _fallback_model: fallback_model,
    }
}

impl routing_core::HintRouter {
    /// Assemble a test router from named provider handles and `(hint, Route)` pairs.
    #[cfg(all(test, not(doctest)))]
    pub(super) fn from_test_parts(b: Vec<(String, BoxedProvider)>, m: Vec<(String, Route)>, f: String) -> Self {
        build_test_hint_router(b, m, f)
    }

    /// Construct a production router from pre-resolved, credential-isolated provider chains.
    pub(super) fn from_resolved(
        primary: (String, BoxedProvider),
        resolved_entries: Vec<(String, String, String, BoxedProvider)>,
        refused_entries: Vec<(String, String)>,
        fallback_model: String,
    ) -> Self {
        let mut backends = Vec::with_capacity(resolved_entries.len() + 1);
        backends.push(primary);
        let mut hint_table = HashMap::with_capacity(resolved_entries.len());
        for (hint_key, label, target_model, chain) in resolved_entries {
            let slot = backends.len();
            backends.push((label, chain));
            hint_table.insert(hint_key, (slot, target_model));
        }
        Self {
            hint_table,
            refused_hints: refused_entries.into_iter().collect(),
            backends,
            primary_slot: 0,
            _fallback_model: fallback_model,
        }
    }

    /// Map `selector` (`"hint:<name>"` or a literal model ID) to `(backend_slot, concrete_model)`.
    pub(super) fn select_destination(&self, selector: &str) -> anyhow::Result<(usize, String)> {
        if let Some(hint_key) = selector.strip_prefix("hint:") {
            validate_user_route_hint(selector)?;
            if let Some((slot, target_model)) = self.hint_table.get(hint_key) {
                return Ok((*slot, target_model.clone()));
            }
            if let Some(reason) = self.refused_hints.get(hint_key) {
                anyhow::bail!("{reason}");
            }
            anyhow::bail!("unknown route hint '{hint_key}'");
        }
        Ok((self.primary_slot, selector.to_owned()))
    }

    fn resolve_backend(&self, selector: &str) -> anyhow::Result<(&str, &dyn Provider, String)> {
        let (slot, target_model) = self.select_destination(selector)?;
        let (label, backend) = self
            .backends
            .get(slot)
            .ok_or_else(|| anyhow::anyhow!("RouterProvider: backend slot {slot} out of bounds"))?;
        Ok((label.as_str(), backend.as_ref(), target_model))
    }
}

#[prx_async_trait]
impl Provider for routing_core::HintRouter {
    fn capabilities_for(&self, model: &str, mode: ProviderRequestMode) -> ProviderCapabilities {
        let Ok((_, backend, target_model)) = self.resolve_backend(model) else {
            return ProviderCapabilities::default();
        };
        backend.capabilities_for(&target_model, mode)
    }

    fn tool_schema_dialect(&self) -> crate::tools::ToolSchemaDialect {
        super::traits::unanimous_dialect(self.backends.iter().map(|(_, b)| b.tool_schema_dialect()))
    }

    fn tool_schema_dialect_for(&self, model: &str) -> crate::tools::ToolSchemaDialect {
        let Ok((_, backend, target_model)) = self.resolve_backend(model) else {
            return self.tool_schema_dialect();
        };
        backend.tool_schema_dialect_for(&target_model)
    }

    fn tool_schema_dialect_of_member(&self, member: &str, model: &str) -> Option<crate::tools::ToolSchemaDialect> {
        self.backends
            .iter()
            .find_map(|(_, backend)| backend.tool_schema_dialect_of_member(member, model))
    }

    async fn chat_with_system(&self, sys: Option<&str>, prompt: &str, m: &str, temp: f64) -> anyhow::Result<String> {
        let (label, backend, target_model) = self.resolve_backend(m)?;
        let shown_label = crate::security::redaction::redact_provider_text(label);
        tracing::info!(provider = %shown_label, model = target_model.as_str(), "routed request");
        backend.chat_with_system(sys, prompt, &target_model, temp).await
    }

    async fn chat_with_history(&'_ self, turns: TurnSlice<'_>, m: &str, temp: f64) -> anyhow::Result<String> {
        let (_, backend, target_model) = self.resolve_backend(m)?;
        backend.chat_with_history(turns, &target_model, temp).await
    }

    async fn chat(&self, req: ChatRequest<'_>, m: &str, temp: f64) -> ReplyOut {
        let (_, backend, target_model) = self.resolve_backend(m)?;
        backend.chat(req, &target_model, temp).await
    }

    async fn chat_traced(&self, req: ChatRequest<'_>, m: &str, temp: f64) -> anyhow::Result<ChatTrace> {
        let (_, backend, target_model) = self.resolve_backend(m)?;
        backend.chat_traced(req, &target_model, temp).await
    }

    async fn chat_with_decision(
        &self,
        decision: &RouteDecision,
        request: ChatRequest<'_>,
        temperature: f64,
    ) -> anyhow::Result<(ChatResponse, ProviderExecutionOutcome)> {
        let (label, backend, target_model) = self.resolve_backend(decision.effective_model())?;
        let mut updated = decision.clone();
        updated.selected.provider = label.to_owned();
        updated.selected.model = target_model;
        backend.chat_with_decision(&updated, request, temperature).await
    }

    async fn chat_with_tools(&self, h: TurnSlice<'_>, f: JsonSlice<'_>, m: &str, t: f64) -> ReplyOut {
        let (_, backend, target_model) = self.resolve_backend(m)?;
        backend.chat_with_tools(h, f, &target_model, t).await
    }

    fn supports_native_tools(&'_ self) -> core::primitive::bool {
        let list = &self.backends;
        list.iter().any(|(_, b)| b.supports_native_tools())
    }

    fn supports_vision(&'_ self) -> core::primitive::bool {
        let list = &self.backends;
        list.iter().any(|(_, b)| b.supports_vision())
    }

    fn supports_streaming(&'_ self) -> core::primitive::bool {
        let list = &self.backends;
        list.iter().any(|(_, b)| b.supports_streaming())
    }

    fn stream_chat_with_history(&self, h: TurnSlice<'_>, m: &str, temp: f64, opts: StreamOptions) -> ChunkStream {
        match self.resolve_backend(m) {
            Ok((_, backend, target_model)) => backend.stream_chat_with_history(h, &target_model, temp, opts),
            Err(err) => {
                let reason = err.to_string();
                Box::pin(stream::once(async move { Err(StreamError::Provider(reason)) }))
            }
        }
    }

    fn stream_chat_with_system(
        &self,
        sys: Option<&str>,
        prompt: &str,
        model_id: &str,
        temp: f64,
        opts: StreamOptions,
    ) -> ChunkStream {
        let mut turns = Vec::with_capacity(usize::from(sys.is_some()) + 1);
        if let Some(sys_text) = sys {
            turns.push(ChatMessage::system(sys_text));
        }
        turns.push(ChatMessage::user(prompt));
        self.stream_chat_with_history(&turns, model_id, temp, opts)
    }

    async fn warmup(&'_ self) -> anyhow::Result<()> {
        for (label, backend) in &self.backends {
            let shown_label = crate::security::redaction::redact_provider_text(label);
            tracing::info!(provider = %shown_label, "Warming up routed provider");
            if let Err(warmup_err) = backend.warmup().await {
                let redacted_err = crate::security::redaction::redact_provider_text(&warmup_err.to_string());
                tracing::warn!(provider = %shown_label, "Warmup failed (non-fatal): {redacted_err}");
            }
        }
        Ok(())
    }
}

#[cfg(feature = "test-mock")]
type MockResponseHook = Arc<dyn Fn() -> anyhow::Result<()> + Send + Sync>;
#[cfg(feature = "test-mock")]
static MOCK_RESPONSE_HOOK: std::sync::OnceLock<MockResponseHook> = std::sync::OnceLock::new();
#[cfg(feature = "test-mock")]
pub(crate) fn install_mock_response_hook(hook: MockResponseHook) -> anyhow::Result<()> {
    MOCK_RESPONSE_HOOK
        .set(hook)
        .map_err(|_| anyhow::anyhow!("mock response hook already installed"))
}

/// Deterministic in-process provider enabled under `#[cfg(test)]` and `feature = "test-mock"`.
#[cfg(any(test, feature = "test-mock"))]
pub(crate) struct MockEnvProvider {
    response: String,
    #[cfg(feature = "test-mock")]
    response_hook: Option<MockResponseHook>,
    tool_call_spec: Option<MockToolCallSpec>,
    call_counter: Arc<AtomicUsize>,
    native_tool_state: AtomicUsize,
    script: Option<MockScript>,
    flavor: Option<String>,
    delay_ms_per_chunk: u64,
    delay_ms_by_prompt: Vec<(String, u64)>,
    hold_while_file: Vec<(String, PathBuf)>,
    error: Option<String>,
    #[cfg(feature = "test-mock")]
    tool_calls_file: Option<PathBuf>,
}

#[cfg(any(test, feature = "test-mock"))]
#[derive(Clone, Debug)]
struct MockToolCallSpec {
    name: String,
    args: String,
}

#[cfg(any(test, feature = "test-mock"))]
#[derive(Clone, Debug, serde::Deserialize)]
struct MockScript {
    chunks: Vec<MockChunk>,
}

#[cfg(any(test, feature = "test-mock"))]
#[derive(Clone, Debug, serde::Deserialize)]
struct MockChunk {
    #[serde(default)]
    delta: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool: Option<MockScriptTool>,
    #[serde(default)]
    is_final: bool,
}

#[cfg(any(test, feature = "test-mock"))]
#[derive(Clone, Debug, serde::Deserialize)]
struct MockScriptTool {
    id: String,
    name: String,
    args: String,
}

#[cfg(any(test, feature = "test-mock"))]
fn script_chunk_to_stream(mc: &MockChunk, idx: usize) -> StreamChunk {
    use crate::providers::traits::ToolCallChunk;
    if let Some(tool) = mc.tool.as_ref() {
        return StreamChunk::tool_call_chunk(vec![ToolCallChunk::new(
            tool.id.clone(),
            tool.name.clone(),
            tool.args.clone(),
            idx,
        )]);
    }
    if mc.is_final {
        return StreamChunk::final_chunk();
    }
    if let Some(r) = mc.reasoning.as_ref() {
        return StreamChunk::reasoning_delta(r.clone());
    }
    StreamChunk::delta(mc.delta.clone().unwrap_or_default())
}

#[cfg(any(test, feature = "test-mock"))]
fn parse_mock_delay_ms_by_prompt(raw: &str) -> Vec<(String, u64)> {
    raw.split([';', ','])
        .filter_map(|entry| {
            let (needle, delay) = entry.split_once('=')?;
            let needle = needle.trim();
            let delay = delay.trim().parse::<u64>().ok()?;
            (!needle.is_empty()).then(|| (needle.to_string(), delay))
        })
        .collect()
}

#[cfg(any(test, feature = "test-mock"))]
fn mock_delay_ms_for_messages(rules: &[(String, u64)], messages: &[ChatMessage]) -> u64 {
    let prompt = mock_last_user_prompt(messages);
    rules
        .iter()
        .find_map(|(needle, delay)| prompt.contains(needle).then_some(*delay))
        .unwrap_or(0)
}

#[cfg(any(test, feature = "test-mock"))]
fn mock_last_user_prompt(messages: &[ChatMessage]) -> &str {
    messages
        .iter()
        .rev()
        .find(|message| message.role == "user")
        .map_or("", |message| message.content.as_str())
}

#[cfg(any(test, feature = "test-mock"))]
fn parse_mock_hold_while_file(raw: &str) -> Vec<(String, PathBuf)> {
    raw.split([';', ','])
        .filter_map(|entry| {
            let (needle, path) = entry.split_once('=')?;
            let needle = needle.trim();
            let path = path.trim();
            (!needle.is_empty() && !path.is_empty()).then(|| (needle.to_string(), PathBuf::from(path)))
        })
        .collect()
}

#[cfg(any(test, feature = "test-mock"))]
fn mock_hold_path_for_messages(rules: &[(String, PathBuf)], messages: &[ChatMessage]) -> Option<PathBuf> {
    let prompt = mock_last_user_prompt(messages);
    rules
        .iter()
        .find(|(needle, _)| prompt.contains(needle.as_str()))
        .map(|(_, path)| path.clone())
}

#[cfg(any(test, feature = "test-mock"))]
fn mock_hold_started_path(path: &std::path::Path) -> PathBuf {
    let mut started = path.to_path_buf();
    match started.extension().and_then(|ext| ext.to_str()) {
        Some(ext) => {
            started.set_extension(format!("{ext}.started"));
        }
        None => {
            started.set_extension("started");
        }
    }
    started
}

#[cfg(any(test, feature = "test-mock"))]
const MOCK_HOLD_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(any(test, feature = "test-mock"))]
async fn mock_wait_while_path_exists(path: Option<&PathBuf>, max_wait: std::time::Duration) {
    let Some(path) = path else {
        return;
    };
    let started = mock_hold_started_path(path);
    if let Err(error) = std::fs::write(&started, b"holding") {
        tracing::warn!(path = %started.display(), error = %error, "mock hold started file");
    }
    let hold = async {
        while path.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    if tokio::time::timeout(max_wait, hold).await.is_err() {
        tracing::warn!(
            path = %path.display(),
            max_wait = ?max_wait,
            "mock hold timed out; proceeding"
        );
    }
}

#[cfg(any(test, feature = "test-mock"))]
fn mock_stream_with_initial_delay(
    chunks: Vec<StreamResult<StreamChunk>>,
    delay_ms: u64,
    hold_while: Option<PathBuf>,
) -> ChunkStream {
    stream::iter(chunks)
        .enumerate()
        .then(move |(idx, chunk)| {
            let hold_while = hold_while.clone();
            async move {
                if idx == 0 {
                    mock_wait_while_path_exists(hold_while.as_ref(), MOCK_HOLD_MAX_WAIT).await;
                    if delay_ms > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    }
                }
                chunk
            }
        })
        .boxed()
}

#[cfg(any(test, feature = "test-mock"))]
impl MockEnvProvider {
    pub(crate) fn from_env() -> Self {
        const DEFAULT_SENTINEL: &str = "[MOCK-DEFAULT-RESPONSE][MOCK-END]";
        let response = match std::env::var("OPENPRX_MOCK_RESPONSE") {
            Ok(v) if !v.trim().is_empty() => v,
            _ => DEFAULT_SENTINEL.to_string(),
        };
        let tool_call_spec = std::env::var("OPENPRX_MOCK_TOOL_CALL").ok().and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (name, args) = trimmed.split_once(':')?;
            let name = name.trim();
            let args = args.trim();
            if name.is_empty() || args.is_empty() {
                return None;
            }
            Some(MockToolCallSpec {
                name: name.to_string(),
                args: args.to_string(),
            })
        });
        let script = std::env::var("OPENPRX_MOCK_SCRIPT").ok().and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            match serde_json::from_str::<MockScript>(trimmed) {
                Ok(s) if !s.chunks.is_empty() => Some(s),
                Ok(_) => {
                    tracing::warn!("OPENPRX_MOCK_SCRIPT parsed successfully but chunks is empty, ignoring");
                    None
                }
                Err(e) => {
                    tracing::warn!(error = %e, "OPENPRX_MOCK_SCRIPT parse failed, falling back to the default path");
                    None
                }
            }
        });
        let flavor = std::env::var("OPENPRX_MOCK_PROVIDER_FLAVOR")
            .ok()
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| matches!(v.as_str(), "anthropic" | "openai" | "gemini"));
        let delay_ms_per_chunk = std::env::var("OPENPRX_MOCK_DELAY_MS_PER_CHUNK")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let delay_ms_by_prompt = std::env::var("OPENPRX_MOCK_DELAY_MS_BY_PROMPT")
            .ok()
            .map(|raw| parse_mock_delay_ms_by_prompt(&raw))
            .unwrap_or_default();
        let hold_while_file = std::env::var("OPENPRX_MOCK_HOLD_WHILE_FILE")
            .ok()
            .map(|raw| parse_mock_hold_while_file(&raw))
            .unwrap_or_default();
        let error = std::env::var("OPENPRX_MOCK_ERROR")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        Self {
            response,
            #[cfg(feature = "test-mock")]
            response_hook: MOCK_RESPONSE_HOOK.get().cloned(),
            tool_call_spec,
            call_counter: Arc::new(AtomicUsize::new(0)),
            native_tool_state: AtomicUsize::new(0),
            script,
            flavor,
            delay_ms_per_chunk,
            delay_ms_by_prompt,
            hold_while_file,
            error,
            #[cfg(feature = "test-mock")]
            tool_calls_file: std::env::var("OPENPRX_MOCK_TOOL_CALLS_FILE")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
        }
    }

    #[cfg(feature = "test-mock")]
    fn response_effect(&self) -> anyhow::Result<()> {
        if let Some(hook) = &self.response_hook {
            hook()?;
        }
        Ok(())
    }

    fn non_streaming_outcome(&self) -> anyhow::Result<String> {
        self.error.as_ref().map_or_else(
            || {
                #[cfg(feature = "test-mock")]
                self.response_effect()?;
                Ok(self.response.clone())
            },
            |message| Err(anyhow::anyhow!("{message}")),
        )
    }
}

#[cfg(feature = "test-mock")]
#[derive(serde::Deserialize)]
struct MockFileToolCall {
    name: String,
    #[serde(default)]
    args: JsonValue,
}

#[cfg(feature = "test-mock")]
static MOCK_FILE_CALL_CURSOR: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "test-mock")]
impl MockEnvProvider {
    fn next_file_tool_call(&self, request: &ChatRequest<'_>) -> Option<crate::providers::ToolCall> {
        let path = self.tool_calls_file.as_ref()?;
        if request.tools.is_none_or(<[crate::tools::ToolSpec]>::is_empty) {
            return None;
        }
        if request
            .messages
            .last()
            .is_some_and(|message| matches!(message.role.as_str(), "tool" | "assistant"))
        {
            return None;
        }
        let raw = std::fs::read_to_string(path).ok()?;
        let entries = match serde_json::from_str::<Vec<MockFileToolCall>>(&raw) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(error = %error, "OPENPRX_MOCK_TOOL_CALLS_FILE parse failed, ignoring");
                return None;
            }
        };
        let index = MOCK_FILE_CALL_CURSOR.fetch_add(1, Ordering::SeqCst);
        let entry = entries.into_iter().nth(index)?;
        Some(crate::providers::ToolCall {
            id: format!("mock-file-call-{index}"),
            name: entry.name,
            arguments: entry.args.to_string(),
        })
    }
}

#[cfg(any(test, feature = "test-mock"))]
#[prx_async_trait]
impl Provider for MockEnvProvider {
    async fn chat_with_system(&self, _s: Option<&str>, _p: &str, _m: &str, _t: f64) -> anyhow::Result<String> {
        self.non_streaming_outcome()
    }

    async fn chat_with_history(&'_ self, _h: TurnSlice<'_>, _m: &str, _t: f64) -> anyhow::Result<String> {
        self.non_streaming_outcome()
    }

    fn supports_native_tools(&'_ self) -> core::primitive::bool {
        true
    }

    async fn chat(&self, request: ChatRequest<'_>, _model: &str, _temperature: f64) -> ReplyOut {
        #[cfg(feature = "test-mock")]
        if let Some(call) = self.next_file_tool_call(&request) {
            return Ok(ChatResponse {
                text: None,
                tool_calls: vec![call],
                reasoning_content: None,
            });
        }
        if let (Some(spec), Some(offered)) = (self.tool_call_spec.as_ref(), request.tools)
            && offered.iter().any(|tool| tool.name == spec.name)
            && (offered.len() == 1
                || request
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == "user")
                    .is_some_and(|message| message.content.contains(spec.name.as_str())))
            && self
                .native_tool_state
                .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            return Ok(ChatResponse {
                text: None,
                tool_calls: vec![crate::providers::ToolCall {
                    id: "mock-collection-call".to_owned(),
                    name: spec.name.clone(),
                    arguments: spec.args.clone(),
                }],
                reasoning_content: None,
            });
        }
        let hold = mock_hold_path_for_messages(&self.hold_while_file, request.messages);
        mock_wait_while_path_exists(hold.as_ref(), MOCK_HOLD_MAX_WAIT).await;
        let _ = self
            .native_tool_state
            .compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst);
        Ok(ChatResponse {
            text: Some(self.non_streaming_outcome()?),
            tool_calls: Vec::new(),
            reasoning_content: None,
        })
    }

    async fn chat_with_tools(&self, _h: TurnSlice<'_>, _f: JsonSlice<'_>, _m: &str, _t: f64) -> ReplyOut {
        Ok(ChatResponse {
            text: Some(self.non_streaming_outcome()?),
            tool_calls: Vec::new(),
            reasoning_content: None,
        })
    }

    async fn warmup(&'_ self) -> anyhow::Result<()> {
        Ok(())
    }

    fn stream_chat_with_history(&self, messages: TurnSlice<'_>, _m: &str, _t: f64, _o: StreamOptions) -> ChunkStream {
        use crate::providers::traits::ToolCallChunk;

        #[cfg(feature = "test-mock")]
        if let Err(error) = self.response_effect() {
            return Box::pin(stream::once(
                async move { Err(StreamError::Provider(error.to_string())) },
            ));
        }
        let counter_val = self.call_counter.fetch_add(1, Ordering::SeqCst);
        let response = self.response.clone();
        let initial_delay = mock_delay_ms_for_messages(&self.delay_ms_by_prompt, messages);
        let hold_while = mock_hold_path_for_messages(&self.hold_while_file, messages);

        if let Some(script) = self.script.as_ref() {
            if let Some(flavor) = &self.flavor {
                tracing::debug!(flavor = %flavor, call = counter_val, "mock SCRIPT stream start");
            }
            let chunks: Vec<StreamResult<StreamChunk>> = if counter_val == 0 {
                script
                    .chunks
                    .iter()
                    .enumerate()
                    .map(|(idx, mc)| Ok(script_chunk_to_stream(mc, idx)))
                    .collect()
            } else {
                let mut out: Vec<StreamResult<StreamChunk>> = script
                    .chunks
                    .iter()
                    .filter_map(|mc| mc.delta.as_ref().map(|d| Ok(StreamChunk::delta(d.clone()))))
                    .collect();
                out.push(Ok(StreamChunk::final_chunk()));
                out
            };
            let chunk_delay = self.delay_ms_per_chunk;
            return stream::iter(chunks)
                .enumerate()
                .then(move |(idx, c)| {
                    let hold_while = hold_while.clone();
                    async move {
                        if idx == 0 {
                            mock_wait_while_path_exists(hold_while.as_ref(), MOCK_HOLD_MAX_WAIT).await;
                            if initial_delay > 0 {
                                tokio::time::sleep(std::time::Duration::from_millis(initial_delay)).await;
                            }
                        }
                        if chunk_delay > 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(chunk_delay)).await;
                        }
                        c
                    }
                })
                .boxed();
        }

        if counter_val == 0
            && let Some(spec) = self.tool_call_spec.as_ref()
        {
            let calls = vec![ToolCallChunk::new(
                format!("mock-call-{counter_val}"),
                spec.name.clone(),
                spec.args.clone(),
                0,
            )];
            return mock_stream_with_initial_delay(
                vec![Ok(StreamChunk::tool_call_chunk(calls)), Ok(StreamChunk::final_chunk())],
                initial_delay,
                hold_while,
            );
        }

        mock_stream_with_initial_delay(
            vec![Ok(StreamChunk::delta(response)), Ok(StreamChunk::final_chunk())],
            initial_delay,
            hold_while,
        )
    }

    fn supports_streaming(&'_ self) -> core::primitive::bool {
        true
    }
}

#[allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[cfg(all(test, not(doctest)))]
mod tests {
    use super::*;

    struct RecordingStub {
        hit_counter: Arc<AtomicUsize>,
        canned_reply: &'static str,
        recorded_model: parking_lot::Mutex<String>,
    }

    fn new_recording_stub(canned_reply: &'static str) -> RecordingStub {
        RecordingStub {
            hit_counter: Arc::new(AtomicUsize::new(0)),
            canned_reply,
            recorded_model: parking_lot::Mutex::new(String::new()),
        }
    }

    impl RecordingStub {
        fn with_reply(canned_reply: &'static str) -> Self {
            new_recording_stub(canned_reply)
        }

        fn hits(&self) -> usize {
            self.hit_counter.load(Ordering::SeqCst)
        }

        fn observed_model(&self) -> String {
            self.recorded_model.lock().clone()
        }
    }

    #[prx_async_trait]
    impl Provider for RecordingStub {
        async fn chat_with_system(&self, _s: Option<&str>, _p: &str, m: &str, _t: f64) -> anyhow::Result<String> {
            self.hit_counter.fetch_add(1, Ordering::SeqCst);
            m.clone_into(&mut self.recorded_model.lock());
            Ok(self.canned_reply.to_owned())
        }
    }

    #[prx_async_trait]
    impl Provider for Arc<RecordingStub> {
        async fn chat_with_system(&self, s: Option<&str>, p: &str, m: &str, t: f64) -> anyhow::Result<String> {
            (**self).chat_with_system(s, p, m, t).await
        }
    }

    struct ToolFlagStub {
        native_flag: bool,
    }

    #[prx_async_trait]
    impl Provider for ToolFlagStub {
        async fn chat_with_system(&self, _s: Option<&str>, _p: &str, _m: &str, _t: f64) -> anyhow::Result<String> {
            Ok("ok".to_owned())
        }

        fn supports_native_tools(&'_ self) -> core::primitive::bool {
            self.native_flag
        }
    }

    struct StreamSpyStub {
        captured_turns: Arc<parking_lot::Mutex<Vec<ChatMessage>>>,
        captured_model: Arc<parking_lot::Mutex<String>>,
    }

    #[prx_async_trait]
    impl Provider for StreamSpyStub {
        async fn chat_with_system(&self, _s: Option<&str>, _p: &str, _m: &str, _t: f64) -> anyhow::Result<String> {
            Ok("ok".to_owned())
        }

        fn stream_chat_with_history(&self, turns: TurnSlice<'_>, m: &str, _t: f64, _o: StreamOptions) -> ChunkStream {
            *self.captured_turns.lock() = turns.to_vec();
            m.clone_into(&mut self.captured_model.lock());
            stream::iter(vec![Ok(StreamChunk::delta("ok")), Ok(StreamChunk::final_chunk())]).boxed()
        }

        fn supports_streaming(&'_ self) -> core::primitive::bool {
            true
        }
    }

    fn build_fixture_router(
        backends: &[(&'static str, &'static str)],
        mappings: &[(&str, &str, &str)],
    ) -> (RouterProvider, Vec<Arc<RecordingStub>>) {
        let mut stubs = Vec::with_capacity(backends.len());
        let mut boxed_backends: Vec<(String, BoxedProvider)> = Vec::with_capacity(backends.len());

        for &(label, reply) in backends {
            let stub = Arc::new(RecordingStub::with_reply(reply));
            boxed_backends.push((label.to_owned(), Box::new(Arc::clone(&stub))));
            stubs.push(stub);
        }

        let mut route_entries = Vec::with_capacity(mappings.len());
        for &(hint_key, target_provider, target_model) in mappings {
            let target = Route {
                provider_name: target_provider.to_owned(),
                model: target_model.to_owned(),
            };
            route_entries.push((hint_key.to_owned(), target));
        }

        let router = RouterProvider::from_test_parts(boxed_backends, route_entries, "fallback-default".to_owned());
        (router, stubs)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn hint_dispatches_to_matching_backend_and_leaves_others_idle() {
        let (router, stubs) = build_fixture_router(
            &[("tier_fast", "fast-out"), ("tier_deep", "deep-out")],
            &[("quick", "tier_fast", "llama-70b"), ("think", "tier_deep", "opus-4")],
        );

        let deep = router
            .simple_chat("hi", "hint:think", 0.4)
            .await
            .expect("test: deep hint succeeds");
        assert_eq!(deep, "deep-out");
        assert_eq!(stubs[1].hits(), 1);
        assert_eq!(stubs[1].observed_model(), "opus-4");
        assert_eq!(stubs[0].hits(), 0);

        let quick = router
            .simple_chat("hi", "hint:quick", 0.4)
            .await
            .expect("test: quick hint succeeds");
        assert_eq!(quick, "fast-out");
        assert_eq!(stubs[0].hits(), 1);
        assert_eq!(stubs[0].observed_model(), "llama-70b");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unmapped_hint_fails_and_plain_model_uses_primary_backend() {
        let (router, stubs) = build_fixture_router(
            &[("main_p", "main-out"), ("alt_p", "alt-out")],
            &[("coding", "alt_p", "codestral")],
        );

        let missing_fut = router.simple_chat("hi", "hint:absent", 0.5);
        let missing_err = missing_fut.await.expect_err("test: unknown hint fails");
        assert!(missing_err.to_string().contains("unknown route hint"));
        assert_eq!(stubs[0].hits(), 0);

        let plain_fut = router.simple_chat("hi", "claude-sonnet-4", 0.5);
        let plain = plain_fut.await.expect("test: non-hint model dispatches to primary");
        assert_eq!(plain, "main-out");
        assert_eq!(stubs[0].hits(), 1);
        assert_eq!(stubs[0].observed_model(), "claude-sonnet-4");
    }

    #[core::prelude::v1::test]
    fn destination_selection_handles_hints_plain_models_and_invalid_entries() {
        let (router, _) = build_fixture_router(
            &[("p0", "ok"), ("p1", "ok")],
            &[("deep", "p1", "opus-4"), ("dangling", "missing_provider", "m")],
        );

        assert!(!router.hint_table.contains_key("dangling"));
        assert_eq!(
            router.select_destination("gpt-4o").expect("test: plain model"),
            (0, "gpt-4o".to_owned())
        );
        assert_eq!(
            router.select_destination("hint:deep").expect("test: valid hint"),
            (1, "opus-4".to_owned())
        );
        assert!(router.select_destination("hint:missing").is_err());
        assert!(router.select_destination("hint:deep\ninjected").is_err());
    }

    #[core::prelude::v1::test]
    fn mock_delay_ms_by_prompt_matches_last_user_message() {
        let rules = parse_mock_delay_ms_by_prompt("A=5000; B = 1000,ignored");
        let messages = vec![
            ChatMessage::system("system"),
            ChatMessage::user("prompt A"),
            ChatMessage::assistant("old"),
            ChatMessage::user("prompt B"),
        ];

        assert_eq!(mock_delay_ms_for_messages(&rules, &messages), 1000);
        assert_eq!(
            mock_delay_ms_for_messages(&rules, &[ChatMessage::user("prompt A")]),
            5000
        );
        assert_eq!(mock_delay_ms_for_messages(&rules, &[ChatMessage::user("prompt C")]), 0);
    }

    #[core::prelude::v1::test]
    fn mock_hold_while_file_matches_last_user_message() {
        let rules = parse_mock_hold_while_file("busy=/tmp/hold-a; other = /tmp/hold-b,ignored");
        let messages = vec![
            ChatMessage::system("system"),
            ChatMessage::user("prompt busy"),
            ChatMessage::assistant("old"),
            ChatMessage::user("prompt other"),
        ];

        assert_eq!(
            mock_hold_path_for_messages(&rules, &messages),
            Some(PathBuf::from("/tmp/hold-b"))
        );
        assert_eq!(
            mock_hold_path_for_messages(&rules, &[ChatMessage::user("prompt busy")]),
            Some(PathBuf::from("/tmp/hold-a"))
        );
        assert_eq!(
            mock_hold_path_for_messages(&rules, &[ChatMessage::user("prompt none")]),
            None
        );
        assert_eq!(
            mock_hold_started_path(std::path::Path::new("/tmp/prx_busy_resume_hold")),
            PathBuf::from("/tmp/prx_busy_resume_hold.started")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn warmup_system_and_tool_calls_forward_to_selected_backend() {
        let (router, stubs) = build_fixture_router(
            &[("tier_fast", "fast-tool"), ("tier_deep", "deep-tool")],
            &[("think", "tier_deep", "opus-4")],
        );

        router.warmup().await.expect("test: warmup succeeds");

        let sys_fut = router.chat_with_system(Some("policy"), "ping", "base-m", 0.3);
        let sys_out = sys_fut.await.expect("test: chat_with_system succeeds");
        assert_eq!(sys_out, "fast-tool");
        assert_eq!(stubs[0].hits(), 1);

        let turns = [ChatMessage::user("invoke tool")];
        let specs = [serde_json::json!({"type": "function", "function": {"name": "probe"}})];

        let direct_fut = router.chat_with_tools(&turns, &specs, "base-m", 0.3);
        let direct_tool = direct_fut.await.expect("test: plain chat_with_tools succeeds");
        assert_eq!(direct_tool.text.as_deref(), Some("fast-tool"));
        assert_eq!(stubs[0].observed_model(), "base-m");

        let hinted_fut = router.chat_with_tools(&turns, &specs, "hint:think", 0.3);
        let hinted_tool = hinted_fut.await.expect("test: hinted chat_with_tools succeeds");
        assert_eq!(hinted_tool.text.as_deref(), Some("deep-tool"));
        assert_eq!(stubs[1].hits(), 1);
        assert_eq!(stubs[1].observed_model(), "opus-4");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stream_chat_with_system_routes_through_history() {
        let captured_turns = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let captured_model = Arc::new(parking_lot::Mutex::new(String::new()));
        let spy = StreamSpyStub {
            captured_turns: Arc::clone(&captured_turns),
            captured_model: Arc::clone(&captured_model),
        };
        let route = Route {
            provider_name: "primary".to_owned(),
            model: "stream-target".to_owned(),
        };
        let router = RouterProvider::from_test_parts(
            vec![("primary".to_owned(), Box::new(spy))],
            vec![("live".to_owned(), route)],
            "base".to_owned(),
        );

        let frames: Vec<_> = router
            .stream_chat_with_system(Some("sys-rule"), "hello", "hint:live", 0.5, StreamOptions::new(false))
            .collect()
            .await;

        assert_eq!(frames.len(), 2);
        assert_eq!(*captured_model.lock(), "stream-target");
        let recorded = captured_turns.lock();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].role, "system");
        assert_eq!(recorded[0].content, "sys-rule");
        assert_eq!(recorded[1].role, "user");
        assert_eq!(recorded[1].content, "hello");
    }

    struct TracingInnerMock {
        provider_label: &'static str,
        canned_reply: &'static str,
        seen_model: Arc<parking_lot::Mutex<String>>,
    }

    #[prx_async_trait]
    impl Provider for TracingInnerMock {
        async fn chat_with_system(&self, _s: Option<&str>, _p: &str, _m: &str, _t: f64) -> anyhow::Result<String> {
            Ok(self.canned_reply.to_owned())
        }

        async fn chat_traced(&self, _req: ChatRequest<'_>, model: &str, _temp: f64) -> anyhow::Result<ChatTrace> {
            use crate::llm::route_decision::{AttemptStatus, ProviderAttempt};
            *self.seen_model.lock() = model.to_string();
            let now = chrono::Utc::now();
            Ok(ChatTrace {
                response: ChatResponse {
                    text: Some(self.canned_reply.to_owned()),
                    tool_calls: Vec::new(),
                    reasoning_content: None,
                },
                attempts: vec![ProviderAttempt {
                    seq: 1,
                    provider: self.provider_label.to_string(),
                    model: model.to_string(),
                    started_at: now,
                    finished_at: now,
                    status: AttemptStatus::Success,
                    error_class: None,
                    error_message: None,
                    provider_response_id: None,
                }],
                final_provider: self.provider_label.to_string(),
                final_model: model.to_string(),
                served_member: None,
                tokens_used: crate::llm::route_decision::TokenUsage::default(),
            })
        }
    }

    #[tokio::test]
    async fn chat_traced_preserves_resolved_provider_and_model_for_hint() {
        let seen_model = Arc::new(parking_lot::Mutex::new(String::new()));
        let inner = TracingInnerMock {
            provider_label: "smart-reliable",
            canned_reply: "smart-answer",
            seen_model: Arc::clone(&seen_model),
        };
        let router = RouterProvider::from_test_parts(
            vec![
                (
                    "default".into(),
                    Box::new(TracingInnerMock {
                        provider_label: "default-reliable",
                        canned_reply: "default-answer",
                        seen_model: Arc::new(parking_lot::Mutex::new(String::new())),
                    }) as BoxedProvider,
                ),
                ("smart".into(), Box::new(inner) as BoxedProvider),
            ],
            vec![(
                "reasoning".into(),
                Route {
                    provider_name: "smart".into(),
                    model: "claude-opus".into(),
                },
            )],
            "default-model".into(),
        );

        let turns = [ChatMessage::user("think")];
        let request = ChatRequest {
            messages: &turns,
            tools: None,
        };
        let trace = router
            .chat_traced(request, "hint:reasoning", 0.5)
            .await
            .expect("routed chat_traced must succeed");

        assert_eq!(trace.final_provider, "smart-reliable");
        assert_ne!(trace.final_provider, "default");
        assert_eq!(trace.final_model, "claude-opus");
        assert_eq!(*seen_model.lock(), "claude-opus");
        assert_eq!(trace.attempts.len(), 1);
        assert_eq!(trace.attempts[0].provider, "smart-reliable");
        assert_eq!(trace.attempts[0].model, "claude-opus");
        assert_eq!(trace.response.text.as_deref(), Some("smart-answer"));
    }

    #[tokio::test]
    async fn chat_traced_non_hint_uses_default_provider_real_attribution() {
        let router = RouterProvider::from_test_parts(
            vec![(
                "primary".into(),
                Box::new(TracingInnerMock {
                    provider_label: "primary-reliable",
                    canned_reply: "ok",
                    seen_model: Arc::new(parking_lot::Mutex::new(String::new())),
                }) as BoxedProvider,
            )],
            vec![],
            "default-model".into(),
        );

        let turns = [ChatMessage::user("hi")];
        let request = ChatRequest {
            messages: &turns,
            tools: None,
        };
        let trace = router.chat_traced(request, "gpt-4o", 0.0).await.expect("must succeed");
        assert_eq!(trace.final_provider, "primary-reliable");
        assert_eq!(trace.final_model, "gpt-4o");
    }

    #[core::prelude::v1::test]
    fn mode_capabilities_follow_the_resolved_route_not_any_provider() {
        let router = RouterProvider::from_test_parts(
            vec![
                (
                    "default".into(),
                    Box::new(ToolFlagStub { native_flag: false }) as BoxedProvider,
                ),
                (
                    "alternate".into(),
                    Box::new(ToolFlagStub { native_flag: true }) as BoxedProvider,
                ),
            ],
            vec![(
                "tools".into(),
                Route {
                    provider_name: "alternate".into(),
                    model: "tool-model".into(),
                },
            )],
            "default-model".into(),
        );

        assert!(router.supports_native_tools());
        assert!(
            !router
                .capabilities_for("plain-model", ProviderRequestMode::NonStreaming)
                .native_tool_calling
        );
        assert!(
            router
                .capabilities_for("hint:tools", ProviderRequestMode::NonStreaming)
                .native_tool_calling
        );
    }

    #[tokio::test]
    async fn mock_wait_while_path_exists_proceeds_after_cap() {
        let dir = tempfile::tempdir().expect("hold dir");
        let path = dir.path().join("never_deleted");
        std::fs::write(&path, b"hold").expect("hold file");
        let cap = std::time::Duration::from_millis(50);
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            mock_wait_while_path_exists(Some(&path), cap),
        )
        .await
        .expect("cap must complete the wait");
        assert!(path.exists(), "cap proceeds without deleting the hold file");
    }

    #[tokio::test]
    async fn native_mock_script_requires_an_offer_and_does_not_repeat() -> anyhow::Result<()> {
        let mut provider = MockEnvProvider::from_env();
        provider.response = "PRX_NATIVE_REPLY".to_owned();
        provider.error = None;
        provider.tool_call_spec = Some(MockToolCallSpec {
            name: "prx_fixture_tool".to_owned(),
            args: "{}".to_owned(),
        });
        let offered = ["prx_other_tool", "prx_fixture_tool"].map(|name| crate::tools::ToolSpec {
            name: name.to_owned(),
            description: "PRX fixture".to_owned(),
            parameters: serde_json::json!({"type":"object"}),
        });
        let request = [ChatMessage::user("Call prx_fixture_tool")];
        let unrelated = [ChatMessage::user("hi")];
        let only_other = std::slice::from_ref(offered.first().expect("test: other tool"));
        let absent = provider
            .chat(
                ChatRequest {
                    messages: &request,
                    tools: Some(only_other),
                },
                "mock",
                0.0,
            )
            .await?;
        assert!(absent.tool_calls.is_empty(), "unoffered calls are never scripted");
        let plain = provider
            .chat(
                ChatRequest {
                    messages: &unrelated,
                    tools: Some(&offered),
                },
                "mock",
                0.0,
            )
            .await?;
        assert!(
            plain.tool_calls.is_empty(),
            "an unrelated turn cannot consume the tool script"
        );
        let proposed = provider
            .chat(
                ChatRequest {
                    messages: &request,
                    tools: Some(&offered),
                },
                "mock",
                0.0,
            )
            .await?;
        assert_eq!(proposed.tool_calls.len(), 1);
        assert_eq!(
            proposed.tool_calls.first().expect("test: one proposal").name,
            "prx_fixture_tool"
        );
        let completed = provider
            .chat(
                ChatRequest {
                    messages: &request,
                    tools: Some(&offered),
                },
                "mock",
                0.0,
            )
            .await?;
        assert!(completed.tool_calls.is_empty());
        assert_eq!(completed.text.as_deref(), Some("PRX_NATIVE_REPLY"));
        assert_eq!(
            provider.call_counter.load(Ordering::SeqCst),
            0,
            "native calls never consume the streaming script"
        );
        Ok(())
    }
}
