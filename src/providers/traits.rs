//! Core inference provider trait, turn message contracts, and streaming primitives.

use crate::llm::route_decision::{AttemptStatus, ProviderAttempt, ProviderExecutionOutcome, RouteDecision, TokenUsage};
use crate::tools::{ToolSchemaDialect, ToolSpec};
use async_trait::async_trait as prx_async_trait;
use futures_util::stream::{self, BoxStream};
use serde_json::Value as JsonValue;
use std::future::Future;

type Text = String;

mod models {
    use super::Text;
    use crate::llm::route_decision::{ProviderAttempt, TokenUsage};
    use crate::tools::ToolSpec;
    use reqwest::Error as ReqwestError;
    use serde::{Deserialize, Serialize};
    use serde_json::{Error as SerdeJsonError, Value as JsonValue};
    use std::fmt;
    use std::io::Error as StdIoError;

    type Flag = core::primitive::bool;
    type Count = core::primitive::usize;

    const EMPTY_STRING: String = String::new();
    const ZERO_ESTIMATE: usize = 0;
    const TOKEN_COUNT_OFF: bool = false;

    /// Role-tagged text turn passed across provider chat history APIs.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct DialogueTurn {
        pub role: Text,
        pub content: Text,
    }

    /// Structured tool invocation emitted by an inference model.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct ModelToolCall {
        pub id: Text,
        pub name: Text,
        pub arguments: Text,
    }

    /// Structured model reply carrying optional prose, tool invocations, and thinking trace.
    #[derive(Clone, Debug)]
    pub struct ModelChatReply {
        /// Visible assistant prose (`None` when the turn consists solely of tool calls).
        pub text: core::option::Option<Text>,
        /// Native tool invocations requested during this completion.
        pub tool_calls: Vec<ModelToolCall>,
        /// Internal model reasoning trace preserved separately from visible prose.
        pub reasoning_content: core::option::Option<Text>,
    }

    impl ModelChatReply {
        /// Returns `true` when at least one native tool invocation is present.
        pub const fn has_tool_calls(&self) -> Flag {
            let count = self.tool_calls.len();
            count > 0
        }

        /// Borrow the visible assistant text, or `""` when `self.text` is `None`.
        pub fn text_or_empty(&self) -> &'_ str {
            let empty_fallback = "";
            self.text.as_deref().unwrap_or(empty_fallback)
        }
    }

    /// Borrowed view of conversation history and optional tool specifications for one turn.
    #[derive(Clone, Copy, Debug)]
    pub struct TurnChatRequest<'a> {
        pub messages: &'a [DialogueTurn],
        pub tools: core::option::Option<&'a [ToolSpec]>,
    }

    /// Correlated output of a single tool invocation returned to the model.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct CorrelatedToolOutput {
        pub tool_call_id: Text,
        pub content: Text,
    }

    /// Rich multi-turn transcript entry preserving assistant tool calls and tool outputs.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    #[serde(content = "data", tag = "type")]
    pub enum TranscriptEntry {
        /// Standard role-tagged text turn.
        Chat(DialogueTurn),
        /// Assistant turn containing one or more tool calls alongside optional prose.
        #[allow(clippy::struct_field_names)]
        #[serde(rename = "AssistantToolCalls")]
        r#AssistantToolCalls {
            text: core::option::Option<Text>,
            tool_calls: Vec<ModelToolCall>,
        },
        /// Batch of tool execution results fed back into the transcript.
        ToolResults(Vec<CorrelatedToolOutput>),
    }

    /// Lifecycle status of a [`ToolCallChunk`] in the two-phase streaming protocol.
    #[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
    pub enum ToolCallChunkStatus {
        /// Partial tool-call fragment carrying an `arguments_delta`.
        Streaming,
        /// Final tool-call chunk carrying complete JSON `args` and `arguments_delta = None`.
        #[default]
        Completed,
    }

    /// A tool call surfaced through a streaming response.
    #[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
    pub struct ToolCallChunk {
        /// Correlation ID assigned by the upstream model.
        pub id: Text,
        /// Registered tool identifier matching `ToolSpec::name`.
        pub name: Text,
        /// Complete JSON argument payload when `status == Completed` (empty while `Streaming`).
        pub args: Text,
        /// Zero-based slot index distinguishing concurrent tool calls within a turn.
        pub index: Count,
        /// Incremental JSON substring when `status == Streaming`; `None` when `Completed`.
        pub arguments_delta: core::option::Option<Text>,
        /// Two-phase streaming lifecycle stage (`Completed` by default).
        pub status: ToolCallChunkStatus,
    }

    impl ToolCallChunk {
        /// Construct a fully-buffered (`Completed`) tool call chunk.
        pub fn new(id: impl Into<Text>, name: impl Into<Text>, args: impl Into<Text>, index: Count) -> Self {
            Self {
                id: id.into(),
                name: name.into(),
                args: args.into(),
                index,
                arguments_delta: None,
                status: ToolCallChunkStatus::Completed,
            }
        }

        /// Construct a partial (`Streaming`) tool-call chunk carrying an argument-fragment delta.
        pub fn streaming_delta(
            id: impl Into<Text>,
            name: impl Into<Text>,
            delta: impl Into<Text>,
            index: Count,
        ) -> Self {
            Self {
                id: id.into(),
                name: name.into(),
                args: EMPTY_STRING,
                index,
                arguments_delta: Some(delta.into()),
                status: ToolCallChunkStatus::Streaming,
            }
        }
    }

    /// Incremental frame yielded by a streaming provider completion.
    #[derive(Clone, Debug, Default)]
    pub struct LiveStreamFrame {
        /// Visible assistant text fragment for this frame.
        pub delta: Text,
        /// Dedicated reasoning/thinking fragment kept separate from `delta`.
        pub reasoning: core::option::Option<Text>,
        /// Marks the terminal frame of the stream.
        pub is_final: Flag,
        /// Coarse character-based token estimate (`~4` bytes per token) when requested.
        pub token_count: Count,
        /// Turn-level reported or estimated token metering attached by the adapter.
        pub usage: core::option::Option<TokenUsage>,
        /// Streaming or completed tool-call chunks surfaced on this frame.
        pub tool_calls: Vec<ToolCallChunk>,
        /// Completed network attempt metadata attached by failover/router wrappers.
        pub route_attempt: core::option::Option<ProviderAttempt>,
        /// Internal key of the failover chain member that served the stream.
        pub served_member: core::option::Option<Text>,
        /// Sanitized upstream request/response identifier.
        pub provider_response_id: core::option::Option<Text>,
    }

    const fn build_raw_stream_frame(
        is_final: Flag,
        usage: Option<TokenUsage>,
        calls: Vec<ToolCallChunk>,
    ) -> LiveStreamFrame {
        LiveStreamFrame {
            delta: EMPTY_STRING,
            reasoning: None,
            is_final,
            token_count: ZERO_ESTIMATE,
            usage,
            tool_calls: calls,
            route_attempt: None,
            served_member: None,
            provider_response_id: None,
        }
    }

    const fn build_raw_stream_options(active: Flag) -> LiveStreamOptions {
        LiveStreamOptions {
            enabled: active,
            count_tokens: TOKEN_COUNT_OFF,
            tools: None,
        }
    }

    impl LiveStreamFrame {
        /// Build a non-terminal frame carrying visible assistant text.
        pub fn delta(fragment: impl Into<Text>) -> Self {
            let mut frame = Self::default();
            frame.delta = fragment.into();
            frame
        }

        /// Build a non-terminal frame carrying internal reasoning text only.
        pub fn reasoning_delta(thought: impl Into<Text>) -> Self {
            Self {
                reasoning: Some(thought.into()),
                ..Self::default()
            }
        }

        /// Build a non-terminal frame carrying one or more tool-call chunks.
        pub const fn tool_call_chunk(calls: Vec<ToolCallChunk>) -> Self {
            Self {
                delta: EMPTY_STRING,
                reasoning: None,
                is_final: false,
                token_count: ZERO_ESTIMATE,
                usage: None,
                tool_calls: calls,
                route_attempt: None,
                served_member: None,
                provider_response_id: None,
            }
        }

        /// Build a non-terminal frame carrying turn-level token usage metering.
        pub const fn usage(metered: TokenUsage) -> Self {
            Self {
                delta: EMPTY_STRING,
                reasoning: None,
                is_final: false,
                token_count: ZERO_ESTIMATE,
                usage: Some(metered),
                tool_calls: Vec::new(),
                route_attempt: None,
                served_member: None,
                provider_response_id: None,
            }
        }

        /// Build an empty terminal marker frame (`is_final = true`).
        pub const fn final_chunk() -> Self {
            build_raw_stream_frame(true, None, Vec::new())
        }

        /// Build a terminal frame carrying an error message in `delta`.
        pub fn error(detail: impl Into<Text>) -> Self {
            let mut terminal = Self::final_chunk();
            terminal.delta = detail.into();
            terminal
        }

        /// Attach a sanitized upstream provider response ID to this chunk.
        #[must_use]
        pub fn with_provider_response_id(self, id: Option<Text>) -> Self {
            Self {
                provider_response_id: id,
                ..self
            }
        }

        /// Build a metadata-only frame recording one completed [`ProviderAttempt`].
        pub fn route_attempt(attempt: ProviderAttempt) -> Self {
            Self {
                route_attempt: Some(attempt),
                ..Self::default()
            }
        }

        /// Returns `true` when this frame carries reasoning content and zero visible text.
        pub const fn is_reasoning_only(&self) -> Flag {
            self.delta.is_empty() && self.reasoning.is_some()
        }

        /// Returns `true` when this frame carries at least one [`ToolCallChunk`].
        pub const fn has_tool_calls(&self) -> Flag {
            let count = self.tool_calls.len();
            count > 0
        }

        /// Populate `token_count` using a 4-byte-per-token ceiling across `delta` and `reasoning`.
        #[must_use]
        pub const fn with_token_estimate(mut self) -> Self {
            let reasoning_bytes = match &self.reasoning {
                Some(thought) => thought.len(),
                None => 0,
            };
            let estimated = (self.delta.len() + reasoning_bytes).div_ceil(4);
            self.token_count = estimated;
            return self;
        }
    }

    /// Per-request controls for streaming completion calls.
    #[derive(Clone, Debug, Default)]
    pub struct LiveStreamOptions {
        /// Whether live streaming transport is requested.
        pub enabled: Flag,
        /// Whether adapters should attach per-chunk character-based token estimates.
        pub count_tokens: Flag,
        /// Native tool definitions to expose on the streaming request (`None` omits tools).
        pub tools: core::option::Option<Vec<ToolSpec>>,
    }

    impl LiveStreamOptions {
        /// Initialize streaming options with the given `enabled` toggle.
        pub const fn new(active: Flag) -> Self {
            build_raw_stream_options(active)
        }

        /// Enable per-chunk token estimation on emitted [`LiveStreamFrame`] chunks.
        #[must_use]
        pub const fn with_token_count(mut self) -> Self {
            const COUNT_ENABLED: bool = true;
            self.count_tokens = COUNT_ENABLED;
            return self;
        }

        /// Attach native tool specs to a streaming request, normalizing an empty list to `None`.
        #[must_use]
        pub fn with_tools(self, tools: Vec<ToolSpec>) -> Self {
            Self {
                tools: (!tools.is_empty()).then_some(tools),
                ..self
            }
        }
    }

    /// Failure categories emitted by streaming inference transports.
    #[derive(Debug)]
    pub enum LiveStreamFailure {
        Http(ReqwestError),
        Json(SerdeJsonError),
        InvalidSse(Text),
        Provider(Text),
        /// Upstream HTTP 429/503 rejection prior to emitting stream content.
        RateLimited {
            status: u16,
            retry_after_ms: core::option::Option<u64>,
            message: Text,
        },
        Io(StdIoError),
    }

    fn format_stream_failure(failure: &LiveStreamFailure, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match failure {
            LiveStreamFailure::Http(err) => write!(f, "HTTP error: {err}"),
            LiveStreamFailure::Json(err) => write!(f, "JSON parse error: {err}"),
            LiveStreamFailure::InvalidSse(detail) => write!(f, "Invalid SSE format: {detail}"),
            LiveStreamFailure::Provider(detail) => write!(f, "Provider error: {detail}"),
            LiveStreamFailure::RateLimited { status, message, .. } => {
                write!(f, "Rate limited (HTTP {status}): {message}")
            }
            LiveStreamFailure::Io(err) => write!(f, "IO error: {err}"),
        }
    }

    fn stream_failure_cause(failure: &LiveStreamFailure) -> Option<&(dyn std::error::Error + 'static)> {
        match failure {
            LiveStreamFailure::Http(err) => Some(err),
            LiveStreamFailure::Json(err) => Some(err),
            LiveStreamFailure::Io(err) => Some(err),
            LiveStreamFailure::InvalidSse(_)
            | LiveStreamFailure::Provider(_)
            | LiveStreamFailure::RateLimited { .. } => None,
        }
    }

    impl fmt::Display for LiveStreamFailure {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            format_stream_failure(self, f)
        }
    }

    impl std::error::Error for LiveStreamFailure {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            stream_failure_cause(self)
        }
    }

    impl From<StdIoError> for LiveStreamFailure {
        fn from(err: StdIoError) -> Self {
            Self::Io(err)
        }
    }

    impl From<ReqwestError> for LiveStreamFailure {
        fn from(error: ReqwestError) -> Self {
            Self::Http(error.without_url())
        }
    }

    /// Typed error reported when an endpoint lacks or refuses a required provider capability.
    #[derive(Clone, Debug)]
    pub struct CapabilityRefusalError {
        pub provider: Text,
        pub capability: Text,
        pub message: Text,
    }

    impl fmt::Display for CapabilityRefusalError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(
                f,
                "provider_capability_error provider={} capability={} message={}",
                self.provider, self.capability, self.message
            )
        }
    }

    impl std::error::Error for CapabilityRefusalError {}

    /// Feature flags advertised by a [`super::Provider`] implementation.
    #[derive(Clone, Debug, Default, Eq, PartialEq)]
    pub struct AdapterCapabilities {
        /// Adapter translates [`ToolSpec`] definitions into native wire tool primitives.
        pub native_tool_calling: Flag,
        /// Adapter accepts multimodal image inputs alongside text turns.
        pub vision: Flag,
    }

    /// Wire-ready representation of tool definitions produced by [`super::Provider::convert_tools`].
    #[derive(Clone, Debug)]
    pub enum LoweredToolsPayload {
        /// Google Gemini `functionDeclarations` array.
        Gemini { function_declarations: Vec<JsonValue> },
        /// Anthropic Messages API `tools` array with `input_schema`.
        Anthropic { tools: Vec<JsonValue> },
        /// OpenAI-style Chat Completions `tools` array with nested `function` descriptors.
        OpenAI { tools: Vec<JsonValue> },
        /// Textual XML tool-use instructions injected into the system prompt.
        PromptGuided { instructions: Text },
    }
}

pub use self::models::{
    AdapterCapabilities as ProviderCapabilities, CapabilityRefusalError as ProviderCapabilityError,
    CorrelatedToolOutput as ToolResultMessage, DialogueTurn as ChatMessage, LiveStreamFailure as StreamError,
    LiveStreamFrame as StreamChunk, LiveStreamOptions as StreamOptions, LoweredToolsPayload as ToolsPayload,
    ModelChatReply as ChatResponse, ModelToolCall as ToolCall, ToolCallChunk, ToolCallChunkStatus,
    TranscriptEntry as ConversationMessage, TurnChatRequest as ChatRequest,
};

impl ChatMessage {
    /// Construct a `system`-role instruction turn.
    pub fn system(body: impl Into<Text>) -> Self {
        let content = body.into();
        Self {
            role: Text::from("system"),
            content,
        }
    }

    /// Construct a `user`-role prompt turn.
    pub fn user(body: impl Into<Text>) -> Self {
        let content = body.into();
        Self {
            role: Text::from("user"),
            content,
        }
    }

    /// Construct an `assistant`-role completion turn.
    pub fn assistant(body: impl Into<Text>) -> Self {
        let content = body.into();
        Self {
            role: Text::from("assistant"),
            content,
        }
    }

    /// Construct a `tool`-role execution result turn.
    pub fn tool(body: impl Into<Text>) -> Self {
        let content = body.into();
        Self {
            role: Text::from("tool"),
            content,
        }
    }
}

/// Execution trace for a single `chat` call carrying the real attempt
/// sequence and the provider/model that actually served the request.
#[derive(Clone, Debug)]
pub struct ChatTrace {
    /// The successful response.
    pub response: ChatResponse,
    /// Every attempt made (failures + the terminal success), in order.
    pub attempts: Vec<ProviderAttempt>,
    /// Provider name that actually produced `response`.
    pub final_provider: String,
    /// Model that actually produced `response`.
    pub final_model: String,
    /// The unique key of the failover-chain member that produced `response`;
    /// `None` when the serving provider is not a chain member.
    pub served_member: Option<String>,
    /// Provider-reported or explicitly estimated usage for the successful call.
    pub tokens_used: TokenUsage,
}

/// Alias for fallible streaming provider items.
pub type StreamResult<Item> = Result<Item, StreamError>;

/// Parse an RFC 7231 delta-seconds `Retry-After` HTTP header into milliseconds.
#[must_use]
pub fn retry_after_ms_from_headers(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    let secs = raw.parse::<f64>().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    u64::try_from(std::time::Duration::from_secs_f64(secs).as_millis()).ok()
}

/// Extract a sanitized upstream request/response identifier from HTTP headers
/// (`x-request-id` or `request-id`).
#[must_use]
pub fn response_id_from_headers(headers: &reqwest::header::HeaderMap) -> Option<String> {
    for name in ["x-request-id", "request-id"] {
        if let Some(raw) = headers.get(name).and_then(|value| value.to_str().ok())
            && let Some(id) = crate::llm::route_decision::sanitize_provider_response_id(raw)
        {
            return Some(id);
        }
    }
    None
}

tokio::task_local! {
    static PROMPT_CACHE_KEY: Option<String>;
}

/// Scope a privacy-preserving prompt-cache routing key across a provider call future.
pub fn with_prompt_cache_key<F: Future>(key: Option<String>, work: F) -> impl Future<Output = F::Output> {
    PROMPT_CACHE_KEY.scope(key, work)
}

/// Return the current task's prompt-cache routing key, if one is scoped.
#[must_use]
pub fn current_prompt_cache_key() -> Option<String> {
    PROMPT_CACHE_KEY.try_with(Clone::clone).ok().flatten()
}

/// Return the single [`ToolSchemaDialect`] every candidate agrees on, or
/// [`ToolSchemaDialect::Raw`] when the iterator is empty or heterogeneous.
pub(crate) fn unanimous_dialect<I>(dialects: I) -> ToolSchemaDialect
where
    I: IntoIterator<Item = ToolSchemaDialect>,
{
    let mut dialects = dialects.into_iter();
    let Some(first) = dialects.next() else {
        return ToolSchemaDialect::Raw;
    };
    if dialects.all(|next| next == first) {
        first
    } else {
        ToolSchemaDialect::Raw
    }
}

/// Execution transport mode queried via [`Provider::capabilities_for`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderRequestMode {
    NonStreaming,
    Streaming,
}

type ChunkStream = BoxStream<'static, StreamResult<StreamChunk>>;
type TurnSlice<'a> = &'a [ChatMessage];
type JsonSlice<'a> = &'a [JsonValue];
type ReplyOut = anyhow::Result<models::ModelChatReply>;

/// Unified asynchronous interface implemented by every model inference adapter and router.
#[prx_async_trait]
pub trait Provider: Sync + Send {
    /// Snapshot actual instrumented targets only when an auxiliary owner asks.
    fn accounting_targets(&self, _model: &str) -> Option<super::AccountingTargets> {
        None
    }

    /// True only when auxiliary `chat_traced` instruments every physical request.
    fn supports_attempt_accounting(&self) -> bool {
        false
    }

    /// Static capability summary declared by this adapter (defaults to neither native tools nor vision).
    fn capabilities(&'_ self) -> models::AdapterCapabilities {
        models::AdapterCapabilities::default()
    }

    /// Capabilities for the concrete model and invocation mode that will run.
    fn capabilities_for(&'_ self, _model: &str, mode: ProviderRequestMode) -> models::AdapterCapabilities {
        if mode == ProviderRequestMode::Streaming && !self.supports_streaming() {
            return models::AdapterCapabilities::default();
        }
        models::AdapterCapabilities {
            native_tool_calling: self.supports_native_tools(),
            vision: self.supports_vision(),
        }
    }

    /// Tool-schema lowering dialect applied by this adapter across all models.
    fn tool_schema_dialect(&self) -> ToolSchemaDialect {
        ToolSchemaDialect::Raw
    }

    /// Tool-schema lowering dialect applied by this adapter for `model`.
    fn tool_schema_dialect_for(&self, _model: &str) -> ToolSchemaDialect {
        self.tool_schema_dialect()
    }

    /// Dialect of the failover chain member identified by `member` for `model`.
    fn tool_schema_dialect_of_member(&self, _member: &str, _model: &str) -> Option<ToolSchemaDialect> {
        None
    }

    /// Lower canonical [`ToolSpec`] definitions into this adapter's [`ToolsPayload`] representation.
    fn convert_tools(&'_ self, specs: &[ToolSpec]) -> anyhow::Result<models::LoweredToolsPayload> {
        let rendered = build_tool_instructions_text(specs);
        Ok(models::LoweredToolsPayload::PromptGuided { instructions: rendered })
    }

    /// Single-turn prompt helper without an explicit system instruction.
    async fn simple_chat(&'_ self, prompt: &str, model_id: &str, temp: f64) -> anyhow::Result<Text> {
        self.chat_with_system(None, prompt, model_id, temp).await
    }

    /// Single-turn completion with an optional system instruction.
    async fn chat_with_system(&self, s: Option<&str>, p: &str, m: &str, t: f64) -> anyhow::Result<Text>;

    /// Multi-turn text completion; defaults to forwarding the first system turn and latest user turn.
    async fn chat_with_history(&'_ self, turns: &[ChatMessage], model_id: &str, temp: f64) -> anyhow::Result<Text> {
        let mut sys_prompt = None;
        for turn in turns {
            if turn.role == "system" {
                sys_prompt = Some(turn.content.as_str());
                break;
            }
        }
        let mut latest_user = "";
        for turn in turns {
            if turn.role == "user" {
                latest_user = turn.content.as_str();
            }
        }
        self.chat_with_system(sys_prompt, latest_user, model_id, temp).await
    }

    /// Structured agent-loop completion supporting prompt-guided tool injection when native tools are unavailable.
    async fn chat(&'_ self, req: ChatRequest<'_>, model_id: &str, temp: f64) -> anyhow::Result<models::ModelChatReply> {
        if let Some(specs) = req.tools.filter(|list| !list.is_empty())
            && !self.supports_native_tools()
        {
            let guide_block = match self.convert_tools(specs)? {
                models::LoweredToolsPayload::PromptGuided { instructions: text } => text,
                other => {
                    return Err(anyhow::anyhow!(
                        "Provider returned non-prompt-guided tools payload ({other:?}) while supports_native_tools() is false"
                    ));
                }
            };

            let mut augmented: Vec<ChatMessage> = req.messages.to_vec();
            if let Some(existing_sys) = augmented.iter_mut().find(|turn| turn.role == "system") {
                if !existing_sys.content.is_empty() {
                    existing_sys.content.push_str("\n\n");
                }
                existing_sys.content.push_str(&guide_block);
            } else {
                augmented.insert(0, ChatMessage::system(guide_block));
            }

            let reply_text = self.chat_with_history(&augmented, model_id, temp).await?;
            let reply = models::ModelChatReply {
                text: Some(reply_text),
                tool_calls: vec![],
                reasoning_content: None,
            };
            return Ok(reply);
        }

        let plain_reply = self.chat_with_history(req.messages, model_id, temp).await?;
        let reply = models::ModelChatReply {
            text: Some(plain_reply),
            tool_calls: vec![],
            reasoning_content: None,
        };
        Ok(reply)
    }

    /// Structured chat that also returns a full execution [`ChatTrace`].
    async fn chat_traced(&self, request: ChatRequest<'_>, model: &str, temperature: f64) -> anyhow::Result<ChatTrace> {
        let started_at = chrono::Utc::now();
        let response = self.chat(request, model, temperature).await?;
        let finished_at = chrono::Utc::now();
        Ok(ChatTrace {
            response,
            attempts: vec![ProviderAttempt {
                seq: 1,
                provider: "default".to_string(),
                model: model.to_string(),
                started_at,
                finished_at,
                status: AttemptStatus::Success,
                error_class: None,
                error_message: None,
                provider_response_id: None,
            }],
            final_provider: "default".to_string(),
            final_model: model.to_string(),
            served_member: None,
            tokens_used: TokenUsage::default(),
        })
    }

    /// Execute a routed completion and bind the resulting [`ProviderExecutionOutcome`] to `decision`.
    async fn chat_with_decision(
        &self,
        decision: &RouteDecision,
        request: ChatRequest<'_>,
        temperature: f64,
    ) -> anyhow::Result<(ChatResponse, ProviderExecutionOutcome)> {
        let started_at = chrono::Utc::now();
        let trace = self
            .chat_traced(request, decision.effective_model(), temperature)
            .await?;
        let response_id = trace
            .attempts
            .iter()
            .rev()
            .find(|attempt| attempt.status == AttemptStatus::Success)
            .and_then(|attempt| attempt.provider_response_id.clone());
        let mut outcome =
            ProviderExecutionOutcome::success_for_decision_with_usage(decision, started_at, trace.tokens_used);
        if let Some(id) = response_id {
            if let Some(attempt) = outcome.attempts.last_mut() {
                attempt.provider_response_id = Some(id.clone());
            }
            outcome.provider_response_id = Some(id);
        }
        Ok((trace.response, outcome))
    }

    /// Returns `true` when the adapter exposes API-native tool calling.
    fn supports_native_tools(&'_ self) -> core::primitive::bool {
        let flags = self.capabilities();
        flags.native_tool_calling
    }

    /// Returns `true` when the adapter accepts multimodal vision attachments.
    fn supports_vision(&'_ self) -> core::primitive::bool {
        let flags = self.capabilities();
        flags.vision
    }

    /// Optional pre-flight connection warm-up hook (no-op by default).
    async fn warmup(&'_ self) -> anyhow::Result<()> {
        Ok(())
    }

    /// Execute a multi-turn completion supplying pre-serialized native tool definitions.
    async fn chat_with_tools(&self, h: TurnSlice<'_>, _f: JsonSlice<'_>, m: &str, t: f64) -> ReplyOut {
        let reply_text = self.chat_with_history(h, m, t).await?;
        let reply = models::ModelChatReply {
            text: Some(reply_text),
            tool_calls: vec![],
            reasoning_content: None,
        };
        Ok(reply)
    }

    /// Returns `true` when the adapter implements live streaming responses (`false` by default).
    fn supports_streaming(&'_ self) -> core::primitive::bool {
        false
    }

    /// Stream a single-turn completion with an optional system prompt (empty stream by default).
    fn stream_chat_with_system(&self, _s: Option<&str>, _p: &str, _m: &str, _t: f64, _o: StreamOptions) -> ChunkStream {
        Box::pin(stream::empty())
    }

    /// Stream a multi-turn completion from conversation history.
    fn stream_chat_with_history(&self, _h: &[ChatMessage], _m: &str, _t: f64, _o: StreamOptions) -> ChunkStream {
        let notice = StreamChunk::error("unknown does not support streaming");
        Box::pin(stream::once(async move { Ok(notice) }))
    }
}

/// Render the textual prompt-guided tool protocol block for `tools`.
#[must_use]
pub fn build_tool_instructions_text(specs: &[ToolSpec]) -> Text {
    crate::tools::prompt::render_prompt_guided_tool_protocol(specs)
}

#[cfg(all(test, not(doctest)))]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    struct FullFeatureStub;

    #[prx_async_trait]
    impl Provider for FullFeatureStub {
        fn capabilities(&'_ self) -> models::AdapterCapabilities {
            let mut flags = models::AdapterCapabilities::default();
            flags.native_tool_calling = true;
            flags.vision = true;
            flags
        }

        async fn chat_with_system(&self, _s: Option<&str>, _p: &str, _m: &str, _t: f64) -> anyhow::Result<Text> {
            Ok("stub_ok".to_owned())
        }
    }

    struct ConfigurableNativeStub {
        native_enabled: bool,
    }

    #[prx_async_trait]
    impl Provider for ConfigurableNativeStub {
        fn supports_native_tools(&'_ self) -> core::primitive::bool {
            self.native_enabled
        }

        async fn chat_with_system(&self, _s: Option<&str>, _p: &str, _m: &str, _t: f64) -> anyhow::Result<Text> {
            Ok("stub_reply".to_owned())
        }
    }

    struct SystemEchoStub {
        native_enabled: bool,
        override_instructions: Option<&'static str>,
        emit_invalid_payload: bool,
    }

    #[prx_async_trait]
    impl Provider for SystemEchoStub {
        fn supports_native_tools(&'_ self) -> core::primitive::bool {
            self.native_enabled
        }

        fn convert_tools(&'_ self, specs: &[ToolSpec]) -> anyhow::Result<models::LoweredToolsPayload> {
            if self.emit_invalid_payload {
                let raw_fn = serde_json::json!({"kind": "fn_stub"});
                return Ok(models::LoweredToolsPayload::OpenAI { tools: vec![raw_fn] });
            }
            let rendered = self
                .override_instructions
                .map_or_else(|| build_tool_instructions_text(specs), ToOwned::to_owned);
            Ok(models::LoweredToolsPayload::PromptGuided { instructions: rendered })
        }

        async fn chat_with_system(&self, sys: Option<&str>, _p: &str, _m: &str, _t: f64) -> anyhow::Result<Text> {
            Ok(sys.unwrap_or_default().to_owned())
        }
    }

    fn sample_shell_spec() -> ToolSpec {
        let schema = serde_json::json!({"type": "object", "properties": {"cmd": {"type": "string"}}});
        ToolSpec {
            name: "shell".to_owned(),
            description: "Execute shell commands".to_owned(),
            parameters: schema,
        }
    }

    #[core::prelude::v1::test]
    fn role_constructors_populate_expected_roles_and_bodies() {
        let sys_msg = ChatMessage::system("Follow rules");
        assert_eq!(sys_msg.role, "system");
        assert_eq!(sys_msg.content, "Follow rules");

        let user_msg = ChatMessage::user("Ping");
        assert_eq!(user_msg.role, "user");
        assert_eq!(user_msg.content, "Ping");

        let assistant_msg = ChatMessage::assistant("Pong");
        assert_eq!(assistant_msg.role, "assistant");

        let tool_msg = ChatMessage::tool(r#"{"ok":true}"#);
        assert_eq!(tool_msg.role, "tool");
    }

    #[core::prelude::v1::test]
    fn chat_response_accessors_report_prose_and_tool_presence() {
        let blank = ChatResponse {
            text: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
        };
        assert!(!blank.has_tool_calls(), "test: empty calls vector reports false");
        assert_eq!(blank.text_or_empty(), "");

        let one_call = ToolCall {
            id: "tc_1".to_owned(),
            name: "shell".to_owned(),
            arguments: "{}".to_owned(),
        };
        let populated = ChatResponse {
            text: Some("Running check".to_owned()),
            tool_calls: vec![one_call],
            reasoning_content: None,
        };
        assert!(populated.has_tool_calls(), "test: non-empty calls vector reports true");
        assert_eq!(populated.text_or_empty(), "Running check");
    }

    #[core::prelude::v1::test]
    fn tool_call_and_conversation_message_roundtrip_json() {
        let invocation = ToolCall {
            id: "inv_99".to_owned(),
            name: "file_read".to_owned(),
            arguments: r#"{"path":"Cargo.toml"}"#.to_owned(),
        };
        let encoded_call = serde_json::to_string(&invocation).expect("test: serialize ToolCall");
        assert!(encoded_call.contains("inv_99"));
        assert!(encoded_call.contains("file_read"));

        let chat_turn = ConversationMessage::Chat(ChatMessage::user("status"));
        let encoded_turn = serde_json::to_string(&chat_turn).expect("test: serialize Chat variant");
        assert!(encoded_turn.contains(r#""type":"Chat""#));

        let results_turn = ConversationMessage::ToolResults(vec![ToolResultMessage {
            tool_call_id: "inv_99".to_owned(),
            content: "ok".to_owned(),
        }]);
        let encoded_results = serde_json::to_string(&results_turn).expect("test: serialize ToolResults variant");
        assert!(encoded_results.contains(r#""type":"ToolResults""#));
    }

    #[core::prelude::v1::test]
    fn capability_flags_and_payload_variants_behave_consistently() {
        let baseline = ProviderCapabilities::default();
        assert!(!baseline.native_tool_calling);
        assert!(!baseline.vision);

        let mut enabled = ProviderCapabilities::default();
        enabled.native_tool_calling = true;
        assert_eq!(enabled, enabled.clone());
        assert_ne!(enabled, baseline);

        let stub = FullFeatureStub;
        assert!(stub.supports_native_tools());
        assert!(stub.supports_vision());

        let sample_doc = serde_json::json!({"name": "probe"});
        let payloads = [
            ToolsPayload::Gemini {
                function_declarations: vec![sample_doc.clone()],
            },
            ToolsPayload::Anthropic {
                tools: vec![sample_doc.clone()],
            },
            ToolsPayload::OpenAI {
                tools: vec![sample_doc],
            },
            ToolsPayload::PromptGuided {
                instructions: "protocol".to_owned(),
            },
        ];
        assert_eq!(payloads.len(), 4);
    }

    #[core::prelude::v1::test]
    fn prompt_guided_instructions_render_protocol_and_parameters() {
        let read_schema = serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}});
        let specs = vec![
            sample_shell_spec(),
            ToolSpec {
                name: "file_read".to_owned(),
                description: "Read file contents".to_owned(),
                parameters: read_schema,
            },
        ];
        let rendered = build_tool_instructions_text(&specs);
        assert!(rendered.contains("Tool Use Protocol"));
        assert!(rendered.contains("<tool_call>"));
        assert!(rendered.contains("</tool_call>"));
        assert!(rendered.contains("**shell**"));
        assert!(rendered.contains("**file_read**"));
        assert!(rendered.contains("Parameters:"));

        let empty_rendered = build_tool_instructions_text(&[]);
        assert!(empty_rendered.contains("Tool Use Protocol"));
        assert!(empty_rendered.contains("Available Tools"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn default_chat_injects_prompt_guided_tools_and_validates_payload() {
        let specs = vec![sample_shell_spec()];

        let fallback_stub = ConfigurableNativeStub { native_enabled: false };
        let with_tools = ChatRequest {
            messages: &[ChatMessage::user("run")],
            tools: Some(&specs),
        };
        let fallback_resp = fallback_stub
            .chat(with_tools, "m", 0.5)
            .await
            .expect("test: prompt-guided fallback succeeds");
        assert_eq!(fallback_resp.text.as_deref(), Some("stub_reply"));

        let native_stub = ConfigurableNativeStub { native_enabled: true };
        let no_tools = ChatRequest {
            messages: &[ChatMessage::user("run")],
            tools: core::option::Option::None,
        };
        let plain_resp = native_stub
            .chat(no_tools, "m", 0.5)
            .await
            .expect("test: plain chat succeeds");
        assert_eq!(plain_resp.text.as_deref(), Some("stub_reply"));

        let echo_stub = SystemEchoStub {
            native_enabled: false,
            override_instructions: None,
            emit_invalid_payload: false,
        };
        let non_first_sys = ChatRequest {
            messages: &[ChatMessage::user("hello"), ChatMessage::system("EXISTING_SYS")],
            tools: Some(&specs),
        };
        let merged = echo_stub
            .chat(non_first_sys, "m", 0.5)
            .await
            .expect("test: system append succeeds");
        let merged_body = merged.text.unwrap_or_default();
        assert!(merged_body.contains("EXISTING_SYS"));
        assert!(merged_body.contains("Tool Use Protocol"));

        let custom_stub = SystemEchoStub {
            native_enabled: false,
            override_instructions: Some("OVERRIDDEN_GUIDE"),
            emit_invalid_payload: false,
        };
        let custom_req = ChatRequest {
            messages: &[ChatMessage::system("HEADER"), ChatMessage::user("hello")],
            tools: Some(&specs),
        };
        let custom_body = custom_stub
            .chat(custom_req, "m", 0.5)
            .await
            .expect("test: custom convert_tools succeeds")
            .text
            .unwrap_or_default();
        assert!(custom_body.contains("HEADER"));
        assert!(custom_body.contains("OVERRIDDEN_GUIDE"));

        let broken_stub = SystemEchoStub {
            native_enabled: false,
            override_instructions: None,
            emit_invalid_payload: true,
        };
        let err = broken_stub
            .chat(with_tools, "m", 0.5)
            .await
            .expect_err("test: mismatched payload rejected");
        assert!(err.to_string().contains("non-prompt-guided"));
    }

    #[core::prelude::v1::test]
    fn stream_chunk_and_tool_call_chunk_constructors_preserve_invariants() {
        let completed = ToolCallChunk::new("call_42", "shell", r#"{"cmd":"ls"}"#, 0);
        assert_eq!(completed.id, "call_42");
        assert_eq!(completed.name, "shell");
        assert_eq!(completed.args, r#"{"cmd":"ls"}"#);
        assert_eq!(completed.index, 0);
        assert_eq!(completed.status, ToolCallChunkStatus::Completed);
        assert!(completed.arguments_delta.is_none());

        let wire = serde_json::to_string(&completed).expect("test: serialize ToolCallChunk");
        let decoded: ToolCallChunk = serde_json::from_str(&wire).expect("test: deserialize ToolCallChunk");
        assert_eq!(decoded, completed);

        let text_frame = StreamChunk::delta("hello");
        assert_eq!(text_frame.delta, "hello");
        assert!(!text_frame.has_tool_calls());

        let thought_frame = StreamChunk::reasoning_delta("thinking...");
        assert_eq!(thought_frame.delta.len(), 0);
        assert!(thought_frame.is_reasoning_only());
        assert!(!thought_frame.has_tool_calls());

        let calls = vec![
            ToolCallChunk::new("call_a", "shell", "{}", 0),
            ToolCallChunk::new("call_b", "edit", "{}", 1),
        ];
        let call_frame = StreamChunk::tool_call_chunk(calls.clone());
        assert_eq!(call_frame.delta.len(), 0);
        assert!(!call_frame.is_final);
        assert_eq!(call_frame.tool_calls, calls);
        assert!(call_frame.has_tool_calls());

        assert_eq!(StreamChunk::final_chunk().tool_calls.len(), 0);
        assert_eq!(StreamChunk::error("boom").tool_calls.len(), 0);
        assert!(!StreamChunk::default().has_tool_calls());
    }

    #[core::prelude::v1::test]
    fn two_phase_streaming_tool_chunks_aggregate_to_completed_args() {
        let part_a = ToolCallChunk::streaming_delta("tool_1", "search", r#"{"query":"#, 0);
        let part_b = ToolCallChunk::streaming_delta("tool_1", "search", r#""rust"}"#, 0);
        let terminal = ToolCallChunk::new("tool_1", "search", r#"{"query":"rust"}"#, 0);

        let mut joined = String::new();
        for part in [&part_a, &part_b] {
            assert_eq!(part.status, ToolCallChunkStatus::Streaming);
            assert_eq!(part.args.len(), 0);
            if let Some(fragment) = part.arguments_delta.as_deref() {
                joined.push_str(fragment);
            }
        }
        assert_eq!(joined, terminal.args);
        assert_eq!(part_a.id, terminal.id);
        assert_eq!(part_a.name, terminal.name);
        assert_eq!(part_a.index, terminal.index);
        assert_eq!(ToolCallChunkStatus::default(), ToolCallChunkStatus::Completed);
        assert_eq!(ToolCallChunk::default().status, ToolCallChunkStatus::Completed);
    }

    #[tokio::test]
    async fn secret_url_stream_error_strips_real_request_url() {
        use crate::secret_url_test_support::{DEADLINE, MARKER, dropping_server};
        tokio::time::timeout(DEADLINE, async {
            let (address, server) = dropping_server(1, None).await;
            let error = reqwest::Client::new()
                .get(format!(
                    "http://{address}/v1beta/models/m:streamGenerateContent?alt=sse&key={MARKER}"
                ))
                .send()
                .await
                .expect_err("test: dropped connection must fail");
            let stream = StreamError::from(error);
            for rendered in [
                stream.to_string(),
                format!("{stream:?}"),
                crate::chat::error::TransportError::from(stream).to_string(),
            ] {
                assert!(
                    !rendered.contains(MARKER),
                    "test: transport diagnostic leaked credential: {rendered}"
                );
                assert!(
                    !rendered.contains("/v1beta/") && !rendered.contains("alt=sse"),
                    "test: transport diagnostic retained request path/query: {rendered}"
                );
            }
            server.await.expect("test: join owned listener");
        })
        .await
        .expect("test: stream confidentiality deadline");
    }
}
