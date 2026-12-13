//! The values one turn's rounds share: the inputs fixed for the whole turn
//! (`TurnInputs`) and the state the rounds carry forward and change
//! (`TurnState`).

use std::collections::HashMap;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::agent::turn_contracts::{ChatMode, ToolCallNotification, ToolLoopRuntimeAdapter, ToolLoopTrace};
use crate::llm::route_decision::ProviderUsageAccumulator;

/// Values fixed for the whole turn, read by every round.
pub(super) struct TurnInputs<'a> {
    pub(super) advice: Option<crate::decision_engine::IntentAnalysis>,
    pub(super) channel_name: &'a str,
    pub(super) chat_mode: ChatMode,
    pub(super) silent: bool,
    pub(super) expose_stay_silent: bool,
    pub(super) multimodal_config: &'a crate::config::MultimodalConfig,
    pub(super) compaction_config: Option<&'a crate::config::AgentCompactionConfig>,
    pub(super) service: &'a Arc<crate::runtime::turn_publication::TurnRuntimeService>,
    pub(super) context: &'a Arc<crate::runtime::turn_context::OpenedTurn>,
    pub(super) proof: &'a dyn crate::runtime::turn_source::TurnSourceProof,
    pub(super) provider: &'a dyn crate::providers::Provider,
    pub(super) provider_name: &'a str,
    pub(super) model: &'a str,
    pub(super) temperature: f64,
    pub(super) tools_registry: Arc<Vec<Box<dyn crate::tools::Tool>>>,
    pub(super) observer: &'a dyn crate::observability::Observer,
    pub(super) hooks: &'a crate::hooks::HookManager,
    pub(super) runtime_adapter: ToolLoopRuntimeAdapter,
    pub(super) document_ingest: Option<crate::agent::document_ingest::DocumentIngestRuntime>,
    pub(super) event_fabric: Option<crate::memory::MemoryFabric>,
    pub(super) request_event_scope: Option<crate::memory::MessageEventScope>,
    pub(super) tool_surface_reserve: Option<crate::agent::context_budget::ToolSurfaceReserve>,
    pub(super) cancellation_token: Option<CancellationToken>,
    pub(super) on_delta: Option<tokio::sync::mpsc::Sender<String>>,
    pub(super) on_tool_call: Option<tokio::sync::mpsc::Sender<ToolCallNotification>>,
    pub(super) usage_anchors: crate::context::budget::anchor::UsageAnchors,
    pub(super) parameter_capture: crate::providers::parameter_capture::Capture,
    pub(super) cache_series: crate::agent::prompt_cache_metrics::Series,
    pub(super) read_only_schedule: crate::agent::tool_scheduler::ReadOnlyToolScheduleConfig,
    pub(super) mode_capabilities: crate::providers::ProviderCapabilities,
    pub(super) inherited_exclusions: Vec<String>,
    pub(super) safety_surface: Arc<crate::tools::execution::admission::TurnSurface>,
    /// Un-enriched plain user request captured from `CanonicalHistory` when available,
    /// giving turn-end auto-distillation a stable cross-session fingerprint free of
    /// recalled memory/timestamp preambles.
    pub(super) canonical_user_message: Option<String>,
}

/// The request of one round as it leaves for the provider, with the adapter
/// its tool calls run through.
pub(super) struct PreparedRound {
    pub(super) prepared_messages: crate::multimodal::PreparedMessages,
    pub(super) compiled_tool_context: crate::agent::turn_context::CompiledToolContext,
    pub(super) execution_adapter: ToolLoopRuntimeAdapter,
    pub(super) guarded_delivery: bool,
    pub(super) system_prompt_sha256: Option<String>,
    pub(super) system_prompt_chars: usize,
    pub(super) tool_surface: crate::agent::turn_context::RequestToolMeasurement,
}

/// What the terminal text branch decided for one response.
pub(super) enum TextReply {
    /// A corrective retry: the round runs again without delivering.
    Retry,
    /// The accepted reply, ready for outbound middleware and delivery.
    Deliver(String),
}

/// The budget one round was planned against: the request plan the provider
/// answer settles, and the totals the request event reports.
pub(super) struct RoundBudget {
    pub(super) request_budget: Option<crate::context::budget::anchor::RequestBudget>,
    pub(super) budgeted_totals: Option<(usize, usize)>,
    /// The round's tool-surface hash; `Some` exactly when the round ran
    /// under a compaction config. The trim after the tool results probes the
    /// usage anchors with it.
    pub(super) tool_hash: Option<[u8; 32]>,
}

/// The tool surface of one round: the tools it may expose, their specs and the
/// measures of the request they make up.
pub(super) struct RoundSurface<'t> {
    pub(super) selected_tools: Vec<&'t dyn crate::tools::Tool>,
    pub(super) tool_specs: Vec<crate::tools::ToolSpec>,
    pub(super) appended_names: std::collections::BTreeSet<String>,
    pub(super) decision_fingerprints:
        std::collections::BTreeMap<String, crate::tools::capability::contract::SchemaFingerprint>,
    pub(super) tool_surface: crate::agent::turn_context::RequestToolMeasurement,
    pub(super) tool_surface_counts: crate::agent::context_budget::RequestToolSurfaceCounts,
}

/// Values the rounds of one turn carry forward and change.
pub(super) struct TurnState {
    /// The round counter; the first round is 1.
    pub(super) iteration: usize,
    pub(super) decision_brief: Option<String>,
    pub(super) decision_brief_sha256: Option<String>,
    /// The analysis is recorded once, with the brief the first send carries.
    pub(super) analysis_recorded: bool,
    /// Attribution of the final returning turn. Each provider call overwrites
    /// it with that turn's real serving provider/model and attempts.
    pub(super) last_turn_trace: ToolLoopTrace,
    pub(super) usage_accumulator: ProviderUsageAccumulator,
    /// Sticky cross-turn fallback flag, folded into the returned trace.
    pub(super) any_turn_had_fallback: bool,
    pub(super) consecutive_failures: HashMap<String, usize>,
    pub(super) unrecoverable_failures: HashMap<String, u8>,
    /// Canonical `(tool_name, args_json)` of the immediately preceding tool call
    /// and how many consecutive identical invocations have occurred (thrash guard).
    pub(super) last_call_signature: Option<String>,
    pub(super) consecutive_identical_calls: usize,
    pub(super) tool_summary_retry_attempted: bool,
    pub(super) inject_tool_summary_retry_instruction: bool,
    /// Whether this turn ever really dispatched a tool batch. A response that
    /// claims tool use while this is still false is a fabrication.
    pub(super) executed_any_tool_call: bool,
    pub(super) overflow_recovery_passes: usize,
    pub(super) empty_response_retry_attempted: bool,
    pub(super) inject_empty_response_retry_instruction: bool,
    /// Whether this turn updated or set the persistent autonomous `task_plan`.
    pub(super) used_task_plan_tool: bool,
    /// Bounded count of anti-premature-stop continuation nudges issued in this turn.
    pub(super) plan_continuation_nudges: u8,
    /// One-shot corrective/checkpoint aside injected on the next provider round
    /// (keeps system prompt prefix cache intact).
    pub(super) inject_plan_continuation_instruction: Option<String>,
    /// Bounded log of `(trimmed_command, succeeded)` executed via `shell` in this turn,
    /// used to verify `task_plan` `verify_cmd` execution evidence before concluding.
    pub(super) executed_shell_commands: Vec<(String, bool)>,
    /// Bounded log of `(tool_name, redacted_error_snippet)` for failed tool calls in this turn,
    /// used for turn-end automatic failure/recovery distillation (capped at 8 entries).
    pub(super) failed_tool_traces: Vec<(String, String)>,
    /// True when secret redaction modified any captured tool error trace before truncation.
    pub(super) redacted_any_tool_trace: bool,
    /// Deduplicated tool names that succeeded after an earlier tool failure in this turn,
    /// indicating in-turn recovery (capped at 8 entries).
    pub(super) recovered_tools: Vec<String>,
    /// Memoized rendered prompt sections and fingerprint of the tool snapshot.
    pub(super) tool_snapshot_render_cache: crate::agent::turn_context::ToolSnapshotRenderCache,
    pub(super) request_tool_surface_cache: crate::agent::turn_context::RequestToolSurfaceCache,
}

impl TurnState {
    pub(super) fn new(
        decision_brief: Option<String>,
        request_tool_surface_cache: crate::agent::turn_context::RequestToolSurfaceCache,
    ) -> Self {
        let decision_brief_sha256 = decision_brief.as_deref().map(crate::agent::prompt::prompt_sha256);
        Self {
            iteration: 0,
            decision_brief,
            decision_brief_sha256,
            analysis_recorded: false,
            last_turn_trace: ToolLoopTrace::default(),
            usage_accumulator: ProviderUsageAccumulator::new(),
            any_turn_had_fallback: false,
            consecutive_failures: HashMap::new(),
            unrecoverable_failures: HashMap::new(),
            last_call_signature: None,
            consecutive_identical_calls: 0,
            tool_summary_retry_attempted: false,
            inject_tool_summary_retry_instruction: false,
            executed_any_tool_call: false,
            overflow_recovery_passes: 0,
            empty_response_retry_attempted: false,
            inject_empty_response_retry_instruction: false,
            used_task_plan_tool: false,
            plan_continuation_nudges: 0,
            inject_plan_continuation_instruction: None,
            executed_shell_commands: Vec::new(),
            failed_tool_traces: Vec::new(),
            redacted_any_tool_trace: false,
            recovered_tools: Vec::new(),
            tool_snapshot_render_cache: crate::agent::turn_context::ToolSnapshotRenderCache::default(),
            request_tool_surface_cache,
        }
    }

    /// Record one executed `shell` command and its success flag, keeping at most
    /// 64 most-recent entries for `task_plan` `verify_cmd` evidence checks.
    pub(super) fn record_shell_command(&mut self, command: &str, succeeded: bool) {
        const MAX_EXECUTED_SHELL_COMMANDS: usize = 64;
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.executed_shell_commands.len() >= MAX_EXECUTED_SHELL_COMMANDS && !self.executed_shell_commands.is_empty()
        {
            self.executed_shell_commands.remove(0);
        }
        self.executed_shell_commands.push((trimmed.to_owned(), succeeded));
    }

    /// Record a tool execution outcome for bounded turn-end failure/recovery distillation.
    pub(super) fn record_tool_outcome(&mut self, tool_name: &str, success: bool, output_or_error: &str) {
        const MAX_FAILED_TOOL_TRACES: usize = 8;
        const MAX_RECOVERED_TOOLS: usize = 8;
        const MAX_ERROR_SNIPPET_CHARS: usize = 240;

        let name = tool_name.trim();
        if name.is_empty() {
            return;
        }
        if success {
            if !self.failed_tool_traces.is_empty()
                && self.recovered_tools.len() < MAX_RECOVERED_TOOLS
                && !self.recovered_tools.iter().any(|existing| existing == name)
            {
                self.recovered_tools.push(name.to_owned());
            }
            return;
        }

        // Redact secrets BEFORE collapsing/truncating so a secret straddling the
        // truncation boundary can never survive as a partial unredacted prefix.
        let redacted_raw = crate::security::redaction::redact_secrets(output_or_error);
        if redacted_raw != output_or_error {
            self.redacted_any_tool_trace = true;
        }
        let snippet: String = redacted_raw
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(MAX_ERROR_SNIPPET_CHARS)
            .collect();
        if snippet.is_empty() {
            return;
        }
        if self.failed_tool_traces.len() >= MAX_FAILED_TOOL_TRACES && !self.failed_tool_traces.is_empty() {
            self.failed_tool_traces.remove(0);
        }
        self.failed_tool_traces.push((name.to_owned(), snippet));
    }

    /// The trace a returning turn hands back: the cross-turn fallback flag and
    /// the usage total are folded in here, then the trace is taken. Every call
    /// is immediately followed by the turn's `return`.
    pub(super) fn returned_trace(&mut self, context: &crate::runtime::turn_context::OpenedTurn) -> ToolLoopTrace {
        self.last_turn_trace.any_turn_had_fallback = self.any_turn_had_fallback;
        self.last_turn_trace.tokens_used = self.usage_accumulator.finish();
        self.last_turn_trace.execution_trace = Some(context.terminal_execution_trace());
        std::mem::take(&mut self.last_turn_trace)
    }
}
