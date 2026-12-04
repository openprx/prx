use crate::llm::route_decision::{ProviderAttempt, ProviderExecutionOutcome, RouteDecision, TokenUsage};
use crate::tools::ToolSpec;
use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};

/// A single message in a conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }

    pub fn tool(content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: content.into(),
        }
    }
}

/// A tool call requested by the LLM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// An LLM response that may contain text, tool calls, or both.
#[derive(Debug, Clone)]
pub struct ChatResponse {
    /// Text content of the response (may be empty if only tool calls).
    pub text: Option<String>,
    /// Tool calls requested by the LLM.
    pub tool_calls: Vec<ToolCall>,
    /// Reasoning/thinking content from thinking-mode models (e.g. Kimi Code).
    /// Preserved across turns so the provider can re-attach it to history messages.
    pub reasoning_content: Option<String>,
}

impl ChatResponse {
    /// True when the LLM wants to invoke at least one tool.
    pub const fn has_tool_calls(&self) -> bool {
        !self.tool_calls.is_empty()
    }

    /// Convenience: return text content or empty string.
    pub fn text_or_empty(&self) -> &str {
        self.text.as_deref().unwrap_or("")
    }
}

/// Execution trace for a single `chat` call carrying the real attempt
/// sequence and the provider/model that actually served the request.
///
/// Produced by [`Provider::chat_traced`]. The non-streaming `ReliableProvider`
/// builds a full trace from its three-level failover loop (model chain ×
/// provider × retry); other providers fall back to a synthetic single-attempt
/// trace via the default trait implementation.
///
/// FIX-P0-30 / FIX-P0-31: this is the channel by which the *actual* serving
/// model and the *complete* attempt timeline are threaded back up to the chat
/// orchestration layer (which previously attributed everything to the routed
/// `decision.selected.model`).
#[derive(Debug, Clone)]
pub struct ChatTrace {
    /// The successful response.
    pub response: ChatResponse,
    /// Every attempt made (failures + the terminal success), in order.
    pub attempts: Vec<ProviderAttempt>,
    /// Provider name that actually produced `response`.
    pub final_provider: String,
    /// Model that actually produced `response`.
    pub final_model: String,
    /// The unique key of the failover-chain member that produced `response`
    /// (INT-2B B3f, D-068 (2)); `None` when the serving provider is not a
    /// chain member. `final_provider` is the member's display name, which
    /// is redacted, so two members whose URLs differ only in their password
    /// print the same; this key tells them apart. It is for identifying the
    /// member inside the process (for example its tool-schema dialect) and is
    /// never printed or recorded.
    pub served_member: Option<String>,
    /// Provider-reported or explicitly estimated usage for the successful call.
    pub tokens_used: TokenUsage,
}

/// Request payload for provider chat calls.
#[derive(Debug, Clone, Copy)]
pub struct ChatRequest<'a> {
    pub messages: &'a [ChatMessage],
    pub tools: Option<&'a [ToolSpec]>,
}

/// A tool result to feed back to the LLM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResultMessage {
    pub tool_call_id: String,
    pub content: String,
}

/// A message in a multi-turn conversation, including tool interactions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum ConversationMessage {
    /// Regular chat message (system, user, assistant).
    Chat(ChatMessage),
    /// Tool calls from the assistant (stored for history fidelity).
    AssistantToolCalls {
        text: Option<String>,
        tool_calls: Vec<ToolCall>,
    },
    /// Results of tool executions, fed back to the LLM.
    ToolResults(Vec<ToolResultMessage>),
}

/// Lifecycle status of a [`ToolCallChunk`] in the two-phase streaming protocol.
///
/// **S3 T3-0**: providers may emit tool-call information either as a single
/// fully-buffered `Completed` chunk (legacy "completion protocol") or as a
/// sequence of `Streaming` chunks carrying argument deltas followed by a final
/// `Completed` chunk with full args (incremental protocol).
///
/// Driver consumers MUST treat both protocols as semantically equivalent at
/// turn boundaries: aggregating `Streaming` deltas and reading `Completed.args`
/// MUST yield the same JSON string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ToolCallChunkStatus {
    /// Partial tool-call fragment carrying an `arguments_delta`. `args` SHOULD
    /// be empty in this state; consumers MUST NOT rely on `args` until a
    /// `Completed` chunk arrives.
    Streaming,
    /// Final tool-call chunk. `args` contains the full JSON argument string
    /// the provider has buffered (or aggregated from preceding `Streaming`
    /// deltas). `arguments_delta` MUST be `None`.
    #[default]
    Completed,
}

/// A tool call surfaced through a streaming response.
///
/// **5a-5 protocol layer**: when a provider detects in the SSE stream that the LLM wants to call a
/// tool, it emits a `StreamChunk` carrying `tool_calls`. `index` distinguishes concurrent tool calls
/// within a single turn.
///
/// **S3 T3-0 protocol extension (two-phase)**: adds the two fields `status` + `arguments_delta`,
/// supporting incremental publication of tool arguments while staying backward compatible:
///
/// 1. **Legacy / Completion protocol** (current OpenAI/Anthropic implementations): after the SSE
///    accumulation completes, the provider emits a single chunk with `status = Completed`,
///    `args = <full JSON>` and `arguments_delta = None`. The driver reads `args` and executes directly.
/// 2. **Streaming / Incremental protocol** (only really enabled by providers from S3 T3-2 on): when the
///    provider parses the first `input_json_delta` it emits one or more chunks with
///    `status = Streaming`, `args = ""` and `arguments_delta = Some(fragment)`; the last chunk must be
///    `status = Completed`, `args = <full JSON>`, `arguments_delta = None`. The driver's aggregation of
///    all deltas must equal Completed.args.
///
/// **Invariants**:
/// - `id` and `name` must stay identical across the whole chunk sequence of one tool call;
/// - at any time, a `Streaming` chunk and its matching `Completed` chunk share the same `index`;
/// - `Completed.arguments_delta` must be `None`;
/// - `Streaming.args` should be `""` (consumers do not rely on this field);
/// - old providers need no change at all (the `ToolCallChunk::new` constructor defaults to `Completed`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ToolCallChunk {
    /// The tool_call_id given by the LLM (the correlation key used when feeding the result back).
    pub id: String,
    /// Tool name (must match the ToolSpec.name registered in tools_registry).
    pub name: String,
    /// Full argument JSON string (the provider has already joined the SSE deltas into complete JSON).
    ///
    /// Should be an empty string in the `Streaming` state; the full JSON in the `Completed` state.
    pub args: String,
    /// Sequence number of concurrent tool calls within one turn (0..N).
    pub index: usize,
    /// **S3 T3-0**: incremental-protocol argument fragment. `Some` only when `status = Streaming`,
    /// carrying the `arguments` delta substring of this SSE frame; must be `None` when `Completed`.
    pub arguments_delta: Option<String>,
    /// **S3 T3-0**: two-phase protocol lifecycle marker.
    /// Defaults to `Completed` so that old providers and the `ToolCallChunk::new` path keep working
    /// without changes.
    pub status: ToolCallChunkStatus,
}

impl ToolCallChunk {
    /// Construct a fully-buffered (`Completed`) tool call chunk.
    ///
    /// This is the legacy / "completion protocol" path used by OpenAI and
    /// Anthropic today; `arguments_delta` is set to `None` and `status` to
    /// [`ToolCallChunkStatus::Completed`].
    pub fn new(id: impl Into<String>, name: impl Into<String>, args: impl Into<String>, index: usize) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            args: args.into(),
            index,
            arguments_delta: None,
            status: ToolCallChunkStatus::Completed,
        }
    }

    /// **S3 T3-0**: Construct a partial (`Streaming`) tool-call chunk carrying
    /// an argument-fragment delta. `args` is intentionally left empty — only
    /// the matching `Completed` chunk (or aggregation of all `Streaming` deltas)
    /// carries the final JSON.
    pub fn streaming_delta(
        id: impl Into<String>,
        name: impl Into<String>,
        delta: impl Into<String>,
        index: usize,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            args: String::new(),
            index,
            arguments_delta: Some(delta.into()),
            status: ToolCallChunkStatus::Streaming,
        }
    }
}

/// A chunk of content from a streaming response.
///
/// Reasoning/thinking content (Anthropic `thinking` blocks, OpenAI
/// `reasoning_content`, Ollama `thinking`) is intentionally separated from the
/// visible `delta` text so chat consumers can choose whether to render it.
/// The default chat consumer drops reasoning from the live stream and only
/// preserves the final aggregated text + reasoning in conversation history.
///
/// **5a-5 extension**: adds the `tool_calls` field (defaults to an empty vec, backward compatible).
/// When a provider detects during streaming that the LLM wants to call a tool it emits a chunk
/// carrying tool_calls; when the driver sees a non-empty tool_calls it enters the tool turn loop.
#[derive(Debug, Clone, Default)]
pub struct StreamChunk {
    /// Visible text delta for this chunk (assistant's "spoken" output).
    pub delta: String,
    /// Reasoning/thinking delta for this chunk (model's internal monologue).
    /// `None` for ordinary text chunks; `Some` only when the provider emits a
    /// dedicated reasoning event.
    pub reasoning: Option<String>,
    /// Whether this is the final chunk.
    pub is_final: bool,
    /// Approximate token count for this chunk (estimated).
    pub token_count: usize,
    /// Provider-reported or explicitly estimated usage carried by this chunk.
    ///
    /// This is separate from `token_count`: `token_count` is a legacy per-delta
    /// chars/4 estimate, while `usage` is turn/call-level metering data with a
    /// source marker.
    pub usage: Option<TokenUsage>,
    /// **5a-5**: Tool calls surfaced in this chunk. Empty for ordinary text;
    /// non-empty when the provider has parsed a tool_use block from the stream.
    ///
    /// The provider is responsible for accumulating all SSE events into a complete tool_call
    /// (id + name + args) before emitting a single chunk; the driver does no incremental parsing.
    pub tool_calls: Vec<ToolCallChunk>,
    /// Reliable/router wrappers attach one completed network-attempt event here.
    /// Content adapters leave it `None`; callers then synthesize one direct
    /// attempt for backward compatibility.
    pub route_attempt: Option<ProviderAttempt>,
    /// Set by a failover chain on the chunk that reports the successful
    /// attempt: the unique key of the member that served
    /// (see [`ChatTrace::served_member`]). Never printed or recorded.
    pub served_member: Option<String>,
    /// Sanitized upstream provider response/request ID captured from the
    /// stream payload (or HTTP response header fallback).
    pub provider_response_id: Option<String>,
}

impl StreamChunk {
    /// Create a new non-final chunk carrying visible text.
    pub fn delta(text: impl Into<String>) -> Self {
        Self {
            delta: text.into(),
            reasoning: None,
            is_final: false,
            token_count: 0,
            usage: None,
            tool_calls: Vec::new(),
            route_attempt: None,
            served_member: None,
            provider_response_id: None,
        }
    }

    /// Create a non-final chunk carrying reasoning/thinking content only.
    /// The visible `delta` is left empty; consumers should not display this
    /// as primary output.
    pub fn reasoning_delta(text: impl Into<String>) -> Self {
        Self {
            delta: String::new(),
            reasoning: Some(text.into()),
            is_final: false,
            token_count: 0,
            usage: None,
            tool_calls: Vec::new(),
            route_attempt: None,
            served_member: None,
            provider_response_id: None,
        }
    }

    /// **5a-5**: Create a non-final chunk carrying tool calls only.
    ///
    /// A provider emits this variant when it detects during streaming that the LLM wants to call a
    /// tool. `delta` is left empty so the UI does not render the tool_call as text tokens. The driver
    /// enters the tool execution turn when it sees `tool_calls.is_empty() == false`.
    pub const fn tool_call_chunk(calls: Vec<ToolCallChunk>) -> Self {
        Self {
            delta: String::new(),
            reasoning: None,
            is_final: false,
            token_count: 0,
            usage: None,
            tool_calls: calls,
            route_attempt: None,
            served_member: None,
            provider_response_id: None,
        }
    }

    /// Create a non-final chunk carrying metered usage only.
    pub const fn usage(usage: TokenUsage) -> Self {
        Self {
            delta: String::new(),
            reasoning: None,
            is_final: false,
            token_count: 0,
            usage: Some(usage),
            tool_calls: Vec::new(),
            route_attempt: None,
            served_member: None,
            provider_response_id: None,
        }
    }

    /// Create a final chunk.
    pub const fn final_chunk() -> Self {
        Self {
            delta: String::new(),
            reasoning: None,
            is_final: true,
            token_count: 0,
            usage: None,
            tool_calls: Vec::new(),
            route_attempt: None,
            served_member: None,
            provider_response_id: None,
        }
    }

    /// Create an error chunk.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            delta: message.into(),
            reasoning: None,
            is_final: true,
            token_count: 0,
            usage: None,
            tool_calls: Vec::new(),
            route_attempt: None,
            served_member: None,
            provider_response_id: None,
        }
    }

    /// Attach a sanitized upstream provider response ID to this chunk.
    #[must_use]
    pub fn with_provider_response_id(mut self, id: Option<String>) -> Self {
        self.provider_response_id = id;
        self
    }

    pub fn route_attempt(attempt: ProviderAttempt) -> Self {
        Self {
            route_attempt: Some(attempt),
            ..Self::default()
        }
    }

    /// True when this chunk carries only reasoning (no visible delta).
    pub const fn is_reasoning_only(&self) -> bool {
        self.delta.is_empty() && self.reasoning.is_some()
    }

    /// **5a-5**: True when this chunk carries tool calls (regardless of delta).
    pub const fn has_tool_calls(&self) -> bool {
        !self.tool_calls.is_empty()
    }

    /// Estimate tokens (rough approximation: ~4 chars per token).
    /// Counts both visible delta and reasoning content.
    pub const fn with_token_estimate(mut self) -> Self {
        let reasoning_len = match &self.reasoning {
            Some(r) => r.len(),
            None => 0,
        };
        self.token_count = (self.delta.len() + reasoning_len).div_ceil(4);
        self
    }
}

/// Options for streaming chat requests.
#[derive(Debug, Clone, Default)]
pub struct StreamOptions {
    /// Whether to enable streaming (default: true).
    pub enabled: bool,
    /// Whether to include token counts in chunks.
    pub count_tokens: bool,
    /// Tool specs to register for native streaming tool calling.
    ///
    /// `None` means do not send tools. `Some(empty)` is normalized to `None`
    /// by [`Self::with_tools`] for the current providers.
    pub tools: Option<Vec<crate::tools::ToolSpec>>,
}

impl StreamOptions {
    /// Create new streaming options with enabled flag.
    pub const fn new(enabled: bool) -> Self {
        Self {
            enabled,
            count_tokens: false,
            tools: None,
        }
    }

    /// Enable token counting.
    pub const fn with_token_count(mut self) -> Self {
        self.count_tokens = true;
        self
    }

    /// Attach native tool specs to a streaming request.
    #[must_use]
    pub fn with_tools(mut self, tools: Vec<crate::tools::ToolSpec>) -> Self {
        self.tools = if tools.is_empty() { None } else { Some(tools) };
        self
    }
}

/// Result type for streaming operations.
pub type StreamResult<T> = std::result::Result<T, StreamError>;

/// Errors that can occur during streaming.
#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error("HTTP error: {0}")]
    Http(reqwest::Error),

    #[error("JSON parse error: {0}")]
    Json(serde_json::Error),

    #[error("Invalid SSE format: {0}")]
    InvalidSse(String),

    #[error("Provider error: {0}")]
    Provider(String),

    /// Upstream rate-limit (429) or temporary unavailability (503) on a
    /// streaming request *before any content was emitted*.
    ///
    /// FIX-P0-33: carries the structured `Retry-After` hint (in milliseconds,
    /// parsed from the real HTTP response header) so the reliability layer can
    /// honor the upstream backoff and retry the **same** provider/model instead
    /// of guessing from the error's textual form. `retry_after_ms` is `None`
    /// when the upstream sent no parseable `Retry-After` header.
    #[error("Rate limited (HTTP {status}): {message}")]
    RateLimited {
        status: u16,
        retry_after_ms: Option<u64>,
        message: String,
    },

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

impl From<reqwest::Error> for StreamError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

/// Parse a `Retry-After` HTTP header into milliseconds.
///
/// FIX-P0-33: handles the RFC 7231 delta-seconds form (`Retry-After: 120`),
/// which is what rate-limiting upstreams (OpenAI / Anthropic / OpenRouter /
/// Gemini / …) send. The alternate HTTP-date form is not parsed here (it is not
/// used for `429`/`503` backoff in practice and would pull in a date-parsing
/// dependency); such a header simply yields `None`, falling back to the
/// reliability layer's own backoff. Returns `None` for a missing, empty,
/// non-numeric, or negative value.
#[must_use]
pub fn retry_after_ms_from_headers(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    // Delta-seconds form: a bare (optionally fractional) non-negative number.
    let secs = raw.parse::<f64>().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    u64::try_from(std::time::Duration::from_secs_f64(secs).as_millis()).ok()
}

/// Extract a sanitized upstream request/response identifier from HTTP headers
/// (`x-request-id` or `request-id`) as a fallback when the response body
/// carries no response ID.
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

/// Scope a privacy-preserving prompt-cache routing key across a provider call
/// future (and any provider streaming tasks spawned via `parameter_capture::spawn`).
pub fn with_prompt_cache_key<F: std::future::Future>(
    key: Option<String>,
    work: F,
) -> impl std::future::Future<Output = F::Output> {
    PROMPT_CACHE_KEY.scope(key, work)
}

/// Return the current task's prompt-cache routing key, if one is scoped.
#[must_use]
pub fn current_prompt_cache_key() -> Option<String> {
    PROMPT_CACHE_KEY.try_with(Clone::clone).ok().flatten()
}

/// The one dialect every candidate agrees on, or `Raw` when they disagree.
///
/// For a caller that cannot say which member or model serves a request.
/// When every candidate would put the same document on the wire, that
/// document is exact whichever one serves. When they disagree there is no
/// exact answer, and picking one member's rewrite would enforce less than was
/// published on the requests the others serve, so the answer is the
/// published document (`Raw`) — the strict side. Nothing here ranks rewrites:
/// the loosening "widest" fold is gone, and callers that know the model ask
/// [`Provider::tool_schema_dialect_for`] instead.
pub(crate) fn unanimous_dialect<I>(dialects: I) -> crate::tools::ToolSchemaDialect
where
    I: IntoIterator<Item = crate::tools::ToolSchemaDialect>,
{
    let mut dialects = dialects.into_iter();
    let Some(first) = dialects.next() else {
        return crate::tools::ToolSchemaDialect::Raw;
    };
    if dialects.all(|next| next == first) {
        first
    } else {
        crate::tools::ToolSchemaDialect::Raw
    }
}

/// Structured error returned when a requested capability is not supported.
#[derive(Debug, Clone, thiserror::Error)]
#[error("provider_capability_error provider={provider} capability={capability} message={message}")]
pub struct ProviderCapabilityError {
    pub provider: String,
    pub capability: String,
    pub message: String,
}

/// Provider capabilities declaration.
///
/// Describes what features a provider supports, enabling intelligent
/// adaptation of tool calling modes and request formatting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderCapabilities {
    /// Whether the provider supports native tool calling via API primitives.
    ///
    /// When `true`, the provider can convert tool definitions to API-native
    /// formats (e.g., Gemini's functionDeclarations, Anthropic's input_schema).
    ///
    /// When `false`, tools must be injected via system prompt as text.
    pub native_tool_calling: bool,
    /// Whether the provider supports vision / image inputs.
    pub vision: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderRequestMode {
    NonStreaming,
    Streaming,
}

/// Provider-specific tool payload formats.
///
/// Different LLM providers require different formats for tool definitions.
/// This enum encapsulates those variations, enabling providers to convert
/// from the unified `ToolSpec` format to their native API requirements.
#[derive(Debug, Clone)]
pub enum ToolsPayload {
    /// Gemini API format (functionDeclarations).
    Gemini {
        function_declarations: Vec<serde_json::Value>,
    },
    /// Anthropic Messages API format (tools with input_schema).
    Anthropic { tools: Vec<serde_json::Value> },
    /// OpenAI Chat Completions API format (tools with function).
    OpenAI { tools: Vec<serde_json::Value> },
    /// Prompt-guided fallback (tools injected as text in system prompt).
    PromptGuided { instructions: String },
}

#[async_trait]
pub trait Provider: Send + Sync {
    /// Snapshot actual instrumented targets only when an auxiliary owner asks.
    fn accounting_targets(&self, _model: &str) -> Option<super::AccountingTargets> {
        None
    }

    /// True only when auxiliary chat_traced instruments every physical request.
    fn supports_attempt_accounting(&self) -> bool {
        false
    }

    /// Query provider capabilities.
    ///
    /// Default implementation returns minimal capabilities (no native tool calling).
    /// Providers should override this to declare their actual capabilities.
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }

    /// Capabilities for the concrete model and invocation mode that will run.
    /// Wrappers must override this when routing/fallback can change the backend.
    fn capabilities_for(&self, _model: &str, mode: ProviderRequestMode) -> ProviderCapabilities {
        if mode == ProviderRequestMode::Streaming && !self.supports_streaming() {
            return ProviderCapabilities::default();
        }
        ProviderCapabilities {
            native_tool_calling: self.supports_native_tools(),
            vision: self.supports_vision(),
        }
    }

    /// Which rewrite of the published tool schemas this provider puts on the
    /// wire.
    ///
    /// A provider that cannot accept the published document rewrites it (see
    /// `SchemaCleanr`), and the model then answers against the rewritten
    /// contract. `ToolExecutionService` validates the answer against the
    /// document named here, so a constraint this provider strips is never
    /// enforced against a model that was never shown it. Override this in the
    /// same implementation that does the rewriting — the two must agree, and
    /// `provider_aliases_agree_with_the_declared_schema_dialect` in
    /// `src/providers/mod.rs` fails if they stop agreeing.
    fn tool_schema_dialect(&self) -> crate::tools::ToolSchemaDialect {
        crate::tools::ToolSchemaDialect::Raw
    }

    /// Which rewrite of the published tool schemas this provider puts on the
    /// wire for a request to `model`.
    ///
    /// This is the hook a caller that knows the model uses: a provider that
    /// serves several models (an endpoint with per-model declarations, a
    /// router, a failover chain) answers for the member and model that serve
    /// this request instead of folding every member into one answer.
    /// Providers with one fixed rewrite keep the default.
    fn tool_schema_dialect_for(&self, _model: &str) -> crate::tools::ToolSchemaDialect {
        self.tool_schema_dialect()
    }

    /// The dialect of the chain member identified by `member` for `model`, or
    /// `None` when this provider has no such member. `member` is the
    /// [`ChatTrace::served_member`] key when the trace carries one, otherwise
    /// its `final_provider` name. Chains answer
    /// for the one member that actually served, so a fallback across
    /// provider families is validated against the fallback's own rewrite.
    fn tool_schema_dialect_of_member(&self, _member: &str, _model: &str) -> Option<crate::tools::ToolSchemaDialect> {
        None
    }

    /// Convert tool specifications to provider-native format.
    ///
    /// Default implementation returns `PromptGuided` payload, which injects
    /// tool documentation into the system prompt as text. Providers with
    /// native tool calling support should override this to return their
    /// specific format (Gemini, Anthropic, OpenAI).
    ///
    /// # Errors
    ///
    /// Returns an error when a tool's published schema cannot be lowered to
    /// what this provider accepts. The tool is then not offered and the caller
    /// is told which one and why, rather than the payload quietly shrinking.
    fn convert_tools(&self, tools: &[ToolSpec]) -> anyhow::Result<ToolsPayload> {
        Ok(ToolsPayload::PromptGuided {
            instructions: build_tool_instructions_text(tools),
        })
    }

    /// Simple one-shot chat (single user message, no explicit system prompt).
    ///
    /// This is the preferred API for non-agentic direct interactions.
    async fn simple_chat(&self, message: &str, model: &str, temperature: f64) -> anyhow::Result<String> {
        self.chat_with_system(None, message, model, temperature).await
    }

    /// One-shot chat with optional system prompt.
    ///
    /// Kept for compatibility and advanced one-shot prompting.
    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String>;

    /// Multi-turn conversation. Default implementation extracts the last user
    /// message and delegates to `chat_with_system`.
    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let system = messages.iter().find(|m| m.role == "system").map(|m| m.content.as_str());
        let last_user = messages
            .iter()
            .rfind(|m| m.role == "user")
            .map(|m| m.content.as_str())
            .unwrap_or("");
        self.chat_with_system(system, last_user, model, temperature).await
    }

    /// Structured chat API for agent loop callers.
    async fn chat(&self, request: ChatRequest<'_>, model: &str, temperature: f64) -> anyhow::Result<ChatResponse> {
        // If tools are provided but provider doesn't support native tools,
        // inject tool instructions into system prompt as fallback.
        if let Some(tools) = request.tools {
            if !tools.is_empty() && !self.supports_native_tools() {
                let tool_instructions = match self.convert_tools(tools)? {
                    ToolsPayload::PromptGuided { instructions } => instructions,
                    payload => {
                        anyhow::bail!(
                            "Provider returned non-prompt-guided tools payload ({payload:?}) while supports_native_tools() is false"
                        )
                    }
                };
                let mut modified_messages = request.messages.to_vec();

                // Inject tool instructions into an existing system message.
                // If none exists, prepend one to the conversation.
                if let Some(system_message) = modified_messages.iter_mut().find(|m| m.role == "system") {
                    if !system_message.content.is_empty() {
                        system_message.content.push_str("\n\n");
                    }
                    system_message.content.push_str(&tool_instructions);
                } else {
                    modified_messages.insert(0, ChatMessage::system(tool_instructions));
                }

                let text = self.chat_with_history(&modified_messages, model, temperature).await?;
                return Ok(ChatResponse {
                    text: Some(text),
                    tool_calls: Vec::new(),
                    reasoning_content: None,
                });
            }
        }

        let text = self.chat_with_history(request.messages, model, temperature).await?;
        Ok(ChatResponse {
            text: Some(text),
            tool_calls: Vec::new(),
            reasoning_content: None,
        })
    }

    /// Structured chat that also returns a full execution [`ChatTrace`].
    ///
    /// The default implementation delegates to [`chat`](Provider::chat) and
    /// synthesizes a single-attempt trace (so simple providers need no extra
    /// code). [`ReliableProvider`](crate::providers::reliable::ReliableProvider)
    /// overrides this to surface its real failover attempt sequence and the
    /// provider/model that actually served the request (FIX-P0-30/31).
    async fn chat_traced(&self, request: ChatRequest<'_>, model: &str, temperature: f64) -> anyhow::Result<ChatTrace> {
        use crate::llm::route_decision::AttemptStatus;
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
            .find(|attempt| attempt.status == crate::llm::route_decision::AttemptStatus::Success)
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

    /// Whether provider supports native tool calls over API.
    fn supports_native_tools(&self) -> bool {
        self.capabilities().native_tool_calling
    }

    /// Whether provider supports multimodal vision input.
    fn supports_vision(&self) -> bool {
        self.capabilities().vision
    }

    /// Warm up the HTTP connection pool (TLS handshake, DNS, HTTP/2 setup).
    /// Default implementation is a no-op; providers with HTTP clients should override.
    async fn warmup(&self) -> anyhow::Result<()> {
        Ok(())
    }

    /// Chat with tool definitions for native function calling support.
    /// The default implementation falls back to chat_with_history and returns
    /// an empty tool_calls vector (prompt-based tool use only).
    async fn chat_with_tools(
        &self,
        messages: &[ChatMessage],
        _tools: &[serde_json::Value],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<ChatResponse> {
        let text = self.chat_with_history(messages, model, temperature).await?;
        Ok(ChatResponse {
            text: Some(text),
            tool_calls: Vec::new(),
            reasoning_content: None,
        })
    }

    /// Whether provider supports streaming responses.
    /// Default implementation returns false.
    fn supports_streaming(&self) -> bool {
        false
    }

    /// Streaming chat with optional system prompt.
    /// Returns an async stream of text chunks.
    /// Default implementation falls back to non-streaming chat.
    fn stream_chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: f64,
        _options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        // Default: return an empty stream (not supported)
        stream::empty().boxed()
    }

    /// Streaming chat with history.
    /// Default implementation falls back to stream_chat_with_system with last user message.
    fn stream_chat_with_history(
        &self,
        _messages: &[ChatMessage],
        _model: &str,
        _temperature: f64,
        _options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        // For default implementation, we need to convert to owned strings
        // This is a limitation of the default implementation
        let provider_name = "unknown".to_string();

        // Create a single empty chunk to indicate not supported
        let chunk = StreamChunk::error(format!("{} does not support streaming", provider_name));
        stream::once(async move { Ok(chunk) }).boxed()
    }
}

/// Build tool instructions text for prompt-guided tool calling.
///
/// Generates a formatted text block describing available tools and how to
/// invoke them using XML-style tags. This is used as a fallback when the
/// provider doesn't support native tool calling.
pub fn build_tool_instructions_text(tools: &[ToolSpec]) -> String {
    crate::tools::prompt::render_prompt_guided_tool_protocol(tools)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CapabilityMockProvider;

    #[async_trait]
    impl Provider for CapabilityMockProvider {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                native_tool_calling: true,
                vision: true,
            }
        }

        async fn chat_with_system(
            &self,
            _system_prompt: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: f64,
        ) -> anyhow::Result<String> {
            Ok("ok".into())
        }
    }

    #[test]
    fn chat_message_constructors() {
        let sys = ChatMessage::system("Be helpful");
        assert_eq!(sys.role, "system");
        assert_eq!(sys.content, "Be helpful");

        let user = ChatMessage::user("Hello");
        assert_eq!(user.role, "user");

        let asst = ChatMessage::assistant("Hi there");
        assert_eq!(asst.role, "assistant");

        let tool = ChatMessage::tool("{}");
        assert_eq!(tool.role, "tool");
    }

    #[test]
    fn chat_response_helpers() {
        let empty = ChatResponse {
            text: None,
            tool_calls: vec![],
            reasoning_content: None,
        };
        assert!(!empty.has_tool_calls());
        assert_eq!(empty.text_or_empty(), "");

        let with_tools = ChatResponse {
            text: Some("Let me check".into()),
            tool_calls: vec![ToolCall {
                id: "1".into(),
                name: "shell".into(),
                arguments: "{}".into(),
            }],
            reasoning_content: None,
        };
        assert!(with_tools.has_tool_calls());
        assert_eq!(with_tools.text_or_empty(), "Let me check");
    }

    #[test]
    fn tool_call_serialization() {
        let tc = ToolCall {
            id: "call_123".into(),
            name: "file_read".into(),
            arguments: r#"{"path":"test.txt"}"#.into(),
        };
        let json = serde_json::to_string(&tc).unwrap();
        assert!(json.contains("call_123"));
        assert!(json.contains("file_read"));
    }

    #[test]
    fn conversation_message_variants() {
        let chat = ConversationMessage::Chat(ChatMessage::user("hi"));
        let json = serde_json::to_string(&chat).unwrap();
        assert!(json.contains("\"type\":\"Chat\""));

        let tool_result = ConversationMessage::ToolResults(vec![ToolResultMessage {
            tool_call_id: "1".into(),
            content: "done".into(),
        }]);
        let json = serde_json::to_string(&tool_result).unwrap();
        assert!(json.contains("\"type\":\"ToolResults\""));
    }

    #[test]
    fn provider_capabilities_default() {
        let caps = ProviderCapabilities::default();
        assert!(!caps.native_tool_calling);
        assert!(!caps.vision);
    }

    #[test]
    fn provider_capabilities_equality() {
        let caps1 = ProviderCapabilities {
            native_tool_calling: true,
            vision: false,
        };
        let caps2 = ProviderCapabilities {
            native_tool_calling: true,
            vision: false,
        };
        let caps3 = ProviderCapabilities {
            native_tool_calling: false,
            vision: false,
        };

        assert_eq!(caps1, caps2);
        assert_ne!(caps1, caps3);
    }

    #[test]
    fn supports_native_tools_reflects_capabilities_default_mapping() {
        let provider = CapabilityMockProvider;
        assert!(provider.supports_native_tools());
    }

    #[test]
    fn supports_vision_reflects_capabilities_default_mapping() {
        let provider = CapabilityMockProvider;
        assert!(provider.supports_vision());
    }

    #[test]
    fn tools_payload_variants() {
        // Test Gemini variant
        let gemini = ToolsPayload::Gemini {
            function_declarations: vec![serde_json::json!({"name": "test"})],
        };
        assert!(matches!(gemini, ToolsPayload::Gemini { .. }));

        // Test Anthropic variant
        let anthropic = ToolsPayload::Anthropic {
            tools: vec![serde_json::json!({"name": "test"})],
        };
        assert!(matches!(anthropic, ToolsPayload::Anthropic { .. }));

        // Test OpenAI variant
        let openai = ToolsPayload::OpenAI {
            tools: vec![serde_json::json!({"type": "function"})],
        };
        assert!(matches!(openai, ToolsPayload::OpenAI { .. }));

        // Test PromptGuided variant
        let prompt_guided = ToolsPayload::PromptGuided {
            instructions: "Use tools...".to_string(),
        };
        assert!(matches!(prompt_guided, ToolsPayload::PromptGuided { .. }));
    }

    #[test]
    fn build_tool_instructions_text_format() {
        let tools = vec![
            ToolSpec {
                name: "shell".to_string(),
                description: "Execute commands".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "command": {"type": "string"}
                    }
                }),
            },
            ToolSpec {
                name: "file_read".to_string(),
                description: "Read files".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"}
                    }
                }),
            },
        ];

        let instructions = build_tool_instructions_text(&tools);

        // Check for protocol description
        assert!(instructions.contains("Tool Use Protocol"));
        assert!(instructions.contains("<tool_call>"));
        assert!(instructions.contains("</tool_call>"));

        // Check for tool listings
        assert!(instructions.contains("**shell**"));
        assert!(instructions.contains("Execute commands"));
        assert!(instructions.contains("**file_read**"));
        assert!(instructions.contains("Read files"));

        // Check for parameters
        assert!(instructions.contains("Parameters:"));
        assert!(instructions.contains(r#""type":"object""#));
    }

    #[test]
    fn build_tool_instructions_text_empty() {
        let instructions = build_tool_instructions_text(&[]);

        // Should still have protocol description
        assert!(instructions.contains("Tool Use Protocol"));

        // Should have empty tools section
        assert!(instructions.contains("Available Tools"));
    }

    // Mock provider for testing.
    struct MockProvider {
        supports_native: bool,
    }

    #[async_trait]
    impl Provider for MockProvider {
        fn supports_native_tools(&self) -> bool {
            self.supports_native
        }

        async fn chat_with_system(
            &self,
            _system: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: f64,
        ) -> anyhow::Result<String> {
            Ok("response".to_string())
        }
    }

    #[test]
    fn provider_convert_tools_default() {
        let provider = MockProvider { supports_native: false };

        let tools = vec![ToolSpec {
            name: "test_tool".to_string(),
            description: "A test tool".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        }];

        let payload = provider.convert_tools(&tools).expect("test: tools convert");

        // Default implementation should return PromptGuided.
        assert!(matches!(payload, ToolsPayload::PromptGuided { .. }));

        if let ToolsPayload::PromptGuided { instructions } = payload {
            assert!(instructions.contains("test_tool"));
            assert!(instructions.contains("A test tool"));
        }
    }

    #[tokio::test]
    async fn provider_chat_prompt_guided_fallback() {
        let provider = MockProvider { supports_native: false };

        let tools = vec![ToolSpec {
            name: "shell".to_string(),
            description: "Run commands".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        }];

        let request = ChatRequest {
            messages: &[ChatMessage::user("Hello")],
            tools: Some(&tools),
        };

        let response = provider.chat(request, "model", 0.7).await.unwrap();

        // Should return a response (default impl calls chat_with_history).
        assert!(response.text.is_some());
    }

    #[tokio::test]
    async fn provider_chat_without_tools() {
        let provider = MockProvider { supports_native: true };

        let request = ChatRequest {
            messages: &[ChatMessage::user("Hello")],
            tools: None,
        };

        let response = provider.chat(request, "model", 0.7).await.unwrap();

        // Should work normally without tools.
        assert!(response.text.is_some());
    }

    // Provider that echoes the system prompt for assertions.
    struct EchoSystemProvider {
        supports_native: bool,
    }

    #[async_trait]
    impl Provider for EchoSystemProvider {
        fn supports_native_tools(&self) -> bool {
            self.supports_native
        }

        async fn chat_with_system(
            &self,
            system: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: f64,
        ) -> anyhow::Result<String> {
            Ok(system.unwrap_or_default().to_string())
        }
    }

    // Provider with custom prompt-guided conversion.
    struct CustomConvertProvider;

    #[async_trait]
    impl Provider for CustomConvertProvider {
        fn supports_native_tools(&self) -> bool {
            false
        }

        fn convert_tools(&self, _tools: &[ToolSpec]) -> anyhow::Result<ToolsPayload> {
            Ok(ToolsPayload::PromptGuided {
                instructions: "CUSTOM_TOOL_INSTRUCTIONS".to_string(),
            })
        }

        async fn chat_with_system(
            &self,
            system: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: f64,
        ) -> anyhow::Result<String> {
            Ok(system.unwrap_or_default().to_string())
        }
    }

    // Provider returning an invalid payload for non-native mode.
    struct InvalidConvertProvider;

    #[async_trait]
    impl Provider for InvalidConvertProvider {
        fn supports_native_tools(&self) -> bool {
            false
        }

        fn convert_tools(&self, _tools: &[ToolSpec]) -> anyhow::Result<ToolsPayload> {
            Ok(ToolsPayload::OpenAI {
                tools: vec![serde_json::json!({"type": "function"})],
            })
        }

        async fn chat_with_system(
            &self,
            _system: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: f64,
        ) -> anyhow::Result<String> {
            Ok("should_not_reach".to_string())
        }
    }

    #[tokio::test]
    async fn provider_chat_prompt_guided_preserves_existing_system_not_first() {
        let provider = EchoSystemProvider { supports_native: false };

        let tools = vec![ToolSpec {
            name: "shell".to_string(),
            description: "Run commands".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        }];

        let request = ChatRequest {
            messages: &[ChatMessage::user("Hello"), ChatMessage::system("BASE_SYSTEM_PROMPT")],
            tools: Some(&tools),
        };

        let response = provider.chat(request, "model", 0.7).await.unwrap();
        let text = response.text.unwrap_or_default();

        assert!(text.contains("BASE_SYSTEM_PROMPT"));
        assert!(text.contains("Tool Use Protocol"));
    }

    #[tokio::test]
    async fn provider_chat_prompt_guided_uses_convert_tools_override() {
        let provider = CustomConvertProvider;

        let tools = vec![ToolSpec {
            name: "shell".to_string(),
            description: "Run commands".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        }];

        let request = ChatRequest {
            messages: &[ChatMessage::system("BASE"), ChatMessage::user("Hello")],
            tools: Some(&tools),
        };

        let response = provider.chat(request, "model", 0.7).await.unwrap();
        let text = response.text.unwrap_or_default();

        assert!(text.contains("BASE"));
        assert!(text.contains("CUSTOM_TOOL_INSTRUCTIONS"));
    }

    #[tokio::test]
    async fn provider_chat_prompt_guided_rejects_non_prompt_payload() {
        let provider = InvalidConvertProvider;

        let tools = vec![ToolSpec {
            name: "shell".to_string(),
            description: "Run commands".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        }];

        let request = ChatRequest {
            messages: &[ChatMessage::user("Hello")],
            tools: Some(&tools),
        };

        let err = provider.chat(request, "model", 0.7).await.unwrap_err();
        let message = err.to_string();

        assert!(message.contains("non-prompt-guided"));
    }

    // ─── 5a-5 StreamChunk + ToolCallChunk protocol-layer contract tests ────────

    #[test]
    fn tool_call_chunk_new_constructs_fields() {
        let c = ToolCallChunk::new("call_42", "shell", r#"{"cmd":"ls"}"#, 0);
        assert_eq!(c.id, "call_42");
        assert_eq!(c.name, "shell");
        assert_eq!(c.args, r#"{"cmd":"ls"}"#);
        assert_eq!(c.index, 0);
    }

    #[test]
    fn tool_call_chunk_serde_roundtrip() {
        let original = ToolCallChunk::new("call_1", "edit", r#"{"path":"a.rs"}"#, 2);
        let json = serde_json::to_string(&original).expect("serialize ToolCallChunk");
        let parsed: ToolCallChunk = serde_json::from_str(&json).expect("deserialize ToolCallChunk");
        assert_eq!(parsed, original);
    }

    #[test]
    fn stream_chunk_delta_has_empty_tool_calls() {
        let c = StreamChunk::delta("hello");
        assert_eq!(c.delta, "hello");
        assert!(c.tool_calls.is_empty(), "expected an empty value");
        assert!(!c.has_tool_calls());
    }

    #[test]
    fn stream_chunk_reasoning_has_empty_tool_calls() {
        let c = StreamChunk::reasoning_delta("thinking...");
        assert!(c.delta.is_empty(), "expected an empty value");
        assert!(c.reasoning.is_some());
        assert!(c.tool_calls.is_empty(), "expected an empty value");
        assert!(c.is_reasoning_only());
        assert!(!c.has_tool_calls());
    }

    #[test]
    fn stream_chunk_tool_call_chunk_constructor() {
        let calls = vec![
            ToolCallChunk::new("call_a", "shell", "{}", 0),
            ToolCallChunk::new("call_b", "edit", "{}", 1),
        ];
        let c = StreamChunk::tool_call_chunk(calls.clone());
        assert!(c.delta.is_empty(), "tool_call_chunk has no visible delta");
        assert!(c.reasoning.is_none());
        assert!(!c.is_final);
        assert_eq!(c.tool_calls, calls);
        assert!(c.has_tool_calls());
    }

    #[test]
    fn stream_chunk_final_and_error_have_no_tool_calls() {
        assert!(
            StreamChunk::final_chunk().tool_calls.is_empty(),
            "expected an empty value"
        );
        assert!(
            StreamChunk::error("boom").tool_calls.is_empty(),
            "expected an empty value"
        );
    }

    #[test]
    fn stream_chunk_default_is_backwards_compatible() {
        // The Default impl is what guarantees protocol backward compatibility: every provider still
        // compiles even if it is unaware of 5a-5 — the field is defaulted to Vec::new() and
        // has_tool_calls() == false.
        let c = StreamChunk::default();
        assert!(c.delta.is_empty(), "expected an empty value");
        assert!(c.tool_calls.is_empty(), "expected an empty value");
        assert!(!c.has_tool_calls());
    }

    // ─── S3 T3-0 two-phase (Streaming / Completed) protocol contract tests ─────

    /// Protocol self-consistency: the accumulated `arguments_delta` of the Streaming chunks must equal
    /// the `args` of the final `Completed` chunk; `id` and `name` stay identical across the sequence.
    #[test]
    fn streaming_to_completed_aggregates_arguments() {
        let chunk1 = ToolCallChunk {
            id: "tool_1".into(),
            name: "search".into(),
            args: String::new(),
            index: 0,
            arguments_delta: Some(r#"{"query":"#.into()),
            status: ToolCallChunkStatus::Streaming,
        };
        let chunk2 = ToolCallChunk {
            id: "tool_1".into(),
            name: "search".into(),
            args: String::new(),
            index: 0,
            arguments_delta: Some(r#""rust"}"#.into()),
            status: ToolCallChunkStatus::Streaming,
        };
        let chunk_final = ToolCallChunk {
            id: "tool_1".into(),
            name: "search".into(),
            args: r#"{"query":"rust"}"#.into(),
            index: 0,
            arguments_delta: None,
            status: ToolCallChunkStatus::Completed,
        };

        // Aggregation: the driver side implements this; here we only verify protocol self-consistency.
        let mut aggregated = String::new();
        for c in [&chunk1, &chunk2] {
            if let Some(delta) = c.arguments_delta.as_ref() {
                aggregated.push_str(delta);
            }
        }
        assert_eq!(
            aggregated, chunk_final.args,
            "Streaming accumulation must equal the args of Completed"
        );
        assert_eq!(
            chunk1.id, chunk_final.id,
            "tool id must stay identical across the chunk sequence"
        );
        assert_eq!(
            chunk1.name, chunk_final.name,
            "tool name must stay identical across the chunk sequence"
        );
        assert_eq!(
            chunk1.index, chunk_final.index,
            "tool index must be identical between Streaming and Completed",
        );
        assert_eq!(chunk1.status, ToolCallChunkStatus::Streaming);
        assert_eq!(chunk_final.status, ToolCallChunkStatus::Completed);
        assert!(
            chunk_final.arguments_delta.is_none(),
            "Completed.arguments_delta MUST be None"
        );
    }

    /// The old provider style (emitting only `Completed`) stays valid — `ToolCallChunk::new`
    /// already defaults to `Completed` + `arguments_delta = None`.
    #[test]
    fn legacy_completed_only_still_valid() {
        let chunk = ToolCallChunk::new("tool_1", "search", r#"{"query":"hello"}"#, 0);
        assert_eq!(chunk.status, ToolCallChunkStatus::Completed);
        assert!(chunk.arguments_delta.is_none());
        assert_eq!(chunk.args, r#"{"query":"hello"}"#);

        // Serialization compatibility: a chunk emitted by an old provider still round-trips fine.
        let json = serde_json::to_string(&chunk).expect("serialize legacy chunk");
        let parsed: ToolCallChunk = serde_json::from_str(&json).expect("deserialize legacy chunk");
        assert_eq!(parsed, chunk);
    }

    /// `ToolCallChunkStatus::default()` must be `Completed`, otherwise the derive(Default) generated
    /// `ToolCallChunk::default()` would break the invariants of the existing 5a-5 tests.
    #[test]
    fn default_status_is_completed() {
        let status = ToolCallChunkStatus::default();
        assert_eq!(status, ToolCallChunkStatus::Completed);

        let chunk = ToolCallChunk::default();
        assert_eq!(chunk.status, ToolCallChunkStatus::Completed);
        assert!(chunk.arguments_delta.is_none());
        assert!(chunk.args.is_empty(), "expected an empty value");
    }

    /// Convenience constructor: `streaming_delta` must produce a `Streaming` chunk with empty `args`,
    /// `arguments_delta = Some(...)`, preserving `id` / `name` / `index`.
    #[test]
    fn streaming_delta_constructor_shape() {
        let chunk = ToolCallChunk::streaming_delta("call_x", "edit", r#"{"path":"#, 3);
        assert_eq!(chunk.id, "call_x");
        assert_eq!(chunk.name, "edit");
        assert_eq!(chunk.index, 3);
        assert!(chunk.args.is_empty(), "Streaming chunk MUST have empty args");
        assert_eq!(chunk.arguments_delta.as_deref(), Some(r#"{"path":"#));
        assert_eq!(chunk.status, ToolCallChunkStatus::Streaming);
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
