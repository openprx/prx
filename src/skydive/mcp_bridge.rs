//! Stdio JSON-RPC 2.0 MCP bridge and CLI command definitions for `PRX-Skydive`.
//!
//! Exposes desktop/mobile edge perception and control tools over standard MCP stdio:
//! - `desktop_observe`: return privacy-stripped `AXUIElement` snapshot/delta & `frame_rev`
//! - `desktop_act`: submit an [`EnvelopeFence`]-protected [`ProposedControlAction`]
//! - `overlay_annotate`: register click-through HUD annotations (`exclude_from_capture = true`)
//! - `session_status`: report safety state machine status and Six-Clocks telemetry summary
//! - `session_resume`: enforces unbypassable [`ActorOrigin::LocalHuman`] rule (rejects MCP resume!)
//! - `session_stop`: engage the `< 15 ms` instant kill switch (`SkydiveRuntimeState::Killed`)
//!
//! Security invariant: EVERY JSON-RPC MCP call carries [`ActorOrigin::Mcp`], so an external agent
//! or LLM driving `prx skydive mcp` can NEVER self-confirm destructive actions, NEVER resume after
//! physical takeover, and NEVER reset a latched kill switch.

use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::research::BASELINE_CONTEXT_TOKENS;
use crate::research::joint_regression::SixClocksBreakdown;

use super::aura_protocol::{AuraEnvelope, AuraFramePayload, OverlayAnnotation, SCHEMA_AURA_COMPANION_V1};
use super::contracts::{
    ActionRiskClass, ActorOrigin, ControlDispatcher, ControlSafetyMode, DispatchError, DispatchReceipt, EnvelopeFence,
    ProposedControlAction,
};
use super::perception::{AxPrivacyFilter, AxTreeDelta, AxTreeSnapshot, DirtyTileConfig, PerceptionPipeline};
use super::safety::{ActionOutcome, PhysicalTakeoverDeadband, SkydiveSafetyController};
use super::telemetry::{SixClocksSample, SixClocksTelemetryLogger};
use super::tv_tcp::probe_tv_tcp_state_tick;

/// Protocol version advertised during MCP `initialize`.
pub const SKYDIVE_MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Hard upper bound (1 MiB) on a single incoming stdio JSON-RPC line.
pub const MAX_MCP_LINE_BYTES: usize = 1024 * 1024;
const MAX_MCP_LINE_BYTES_U64: u64 = 1024 * 1024;

/// Maximum number of active overlay annotations retained in memory.
pub const MAX_ACTIVE_OVERLAYS: usize = 64;

/// CLI-selectable initial safety mode for `prx skydive mcp`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum CliSkydiveMode {
    #[default]
    DryRun,
    Guide,
    Background,
    Drive,
}

impl From<CliSkydiveMode> for ControlSafetyMode {
    fn from(value: CliSkydiveMode) -> Self {
        match value {
            CliSkydiveMode::DryRun => Self::DryRun,
            CliSkydiveMode::Guide => Self::Guide,
            CliSkydiveMode::Background => Self::Background,
            CliSkydiveMode::Drive => Self::Drive,
        }
    }
}

/// `prx skydive` CLI subcommands.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
pub enum SkydiveCommands {
    /// Start the `PRX-Skydive` stdio JSON-RPC 2.0 MCP bridge (stdout-clean).
    Mcp {
        /// Initial control safety mode (defaults to `dry-run` fail-closed).
        #[arg(long, value_enum, default_value_t = CliSkydiveMode::DryRun)]
        mode: CliSkydiveMode,
        /// Optional JSONL path for persisting Six-Clocks telemetry cycles.
        #[arg(long)]
        telemetry_path: Option<PathBuf>,
    },
    /// Replay a Six-Clocks JSONL telemetry log and output p50/p95/max latency summary JSON.
    #[command(name = "replay-telemetry")]
    ReplayTelemetry {
        /// Path to a Six-Clocks JSONL file emitted by `SixClocksTelemetryLogger`.
        #[arg(long)]
        path: PathBuf,
    },
    /// Probe a live `tv-tcp/v1` daemon with `SessionInit -> StateTick (0x11) -> JevPreJudge (0x12) + ActionStreamLine (0x13)`.
    #[command(name = "probe-tv-tcp")]
    ProbeTvTcp {
        /// `host:port` of the local or tunneled `tv serve` TCP endpoint.
        #[arg(long, default_value = "127.0.0.1:18080")]
        addr: String,
        /// Model ID passed in `SessionInit`.
        #[arg(long, default_value = "qwen2.5-0.5b")]
        model: String,
        /// Monotonic `frame_rev` stamped into the `StateTick (0x11)` probe frame.
        #[arg(long, default_value_t = 10)]
        frame_rev: u64,
        /// Socket read/write timeout in seconds.
        #[arg(long, default_value_t = 10)]
        timeout_secs: u64,
    },
    /// Print the active `PRX-Skydive` & `aura-companion/v1` safety contract summary as JSON.
    Status,
}

/// Fail-closed default dispatcher used by `prx skydive mcp` when no native OS injector is attached.
#[derive(Clone, Copy, Debug, Default)]
pub struct AuditOnlyDispatcher;

impl ControlDispatcher for AuditOnlyDispatcher {
    fn dispatch_synthetic_os_event(&self, action: &ProposedControlAction) -> Result<DispatchReceipt, DispatchError> {
        Ok(DispatchReceipt {
            action_id: action.action_id.clone(),
            dispatched_frame_rev: action.fence.expected_frame_rev,
            dispatch_ms: 1,
        })
    }
}

/// Stateful edge session combining safety controller, perception pipeline, HUD overlays, and telemetry.
pub struct SkydiveEdgeSession {
    controller: SkydiveSafetyController,
    perception: PerceptionPipeline,
    overlays: Vec<OverlayAnnotation>,
    last_delta: Option<AxTreeDelta>,
    telemetry_logger: Option<SixClocksTelemetryLogger>,
    dispatcher: Box<dyn ControlDispatcher>,
}

impl SkydiveEdgeSession {
    /// Create a new fail-closed edge session with the given safety mode and optional telemetry log.
    #[must_use]
    pub fn new(
        mode: ControlSafetyMode,
        telemetry_path: Option<PathBuf>,
        dispatcher: Box<dyn ControlDispatcher>,
    ) -> Self {
        Self {
            controller: SkydiveSafetyController::new(mode, PhysicalTakeoverDeadband::default()),
            perception: PerceptionPipeline::new(AxPrivacyFilter::default(), DirtyTileConfig::default()),
            overlays: Vec::new(),
            last_delta: None,
            telemetry_logger: telemetry_path.map(SixClocksTelemetryLogger::new),
            dispatcher,
        }
    }

    #[must_use]
    pub const fn controller(&self) -> &SkydiveSafetyController {
        &self.controller
    }

    pub const fn controller_mut(&mut self) -> &mut SkydiveSafetyController {
        &mut self.controller
    }

    /// Ingest a raw accessibility snapshot through the privacy filter and advance the controller's
    /// monotonic `frame_rev`.
    pub fn ingest_snapshot(
        &mut self,
        raw_snapshot: &AxTreeSnapshot,
        audio_partial: Option<String>,
        six_clocks_t0_us: u64,
    ) -> Result<Value> {
        let (tick, delta, redacted_count) = self
            .perception
            .ingest_observation(raw_snapshot, &[], audio_partial, six_clocks_t0_us)
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        self.controller.ingest_tick(&tick);
        self.last_delta = Some(delta.clone());
        Ok(json!({
            "frame_rev": tick.frame_rev,
            "state": self.controller.state(),
            "redacted_secure_fields": redacted_count,
            "delta": delta,
        }))
    }

    /// Record one Six-Clocks cycle into the configured JSONL telemetry file (if enabled).
    pub fn record_six_clocks(&self, breakdown: SixClocksBreakdown) -> Result<()> {
        if let Some(ref logger) = self.telemetry_logger {
            let sample = SixClocksSample::from_breakdown(self.controller.current_frame_rev(), breakdown)?;
            logger.append(&sample)?;
        }
        Ok(())
    }

    fn status_payload(&self) -> Value {
        let telemetry_summary = self
            .telemetry_logger
            .as_ref()
            .and_then(|logger| logger.replay_summary().ok());
        json!({
            "schema": SCHEMA_AURA_COMPANION_V1,
            "baseline_context_tokens": BASELINE_CONTEXT_TOKENS,
            "mode": self.controller.mode(),
            "state": self.controller.state(),
            "current_frame_rev": self.controller.current_frame_rev(),
            "pending_review_action_id": self.controller.pending_review_action_id(),
            "active_overlays": self.overlays.len(),
            "six_clocks_summary": telemetry_summary,
        })
    }

    /// Handle one JSON-RPC 2.0 MCP message and return an optional JSON-RPC response (`None` for
    /// notifications without an `id`).
    pub fn handle_jsonrpc_message(&mut self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or_default();
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        match method {
            "notifications/initialized" => None,
            "ping" => id.map(|req_id| json!({"jsonrpc": "2.0", "id": req_id, "result": {}})),
            "initialize" => id.map(|req_id| {
                let requested_baseline = params
                    .get("baseline_context_tokens")
                    .and_then(Value::as_u64)
                    .or_else(|| {
                        params
                            .get("capabilities")
                            .and_then(|c| c.get("experimental"))
                            .and_then(|e| e.get(SCHEMA_AURA_COMPANION_V1))
                            .and_then(|a| a.get("baseline_context_tokens"))
                            .and_then(Value::as_u64)
                    });
                if let Some(actual) = requested_baseline
                    && actual < BASELINE_CONTEXT_TOKENS
                {
                    return json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {
                            "code": -32602,
                            "message": format!(
                                "baseline_context_tokens={actual} is below required 1M baseline ({BASELINE_CONTEXT_TOKENS})"
                            )
                        }
                    });
                }
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": SKYDIVE_MCP_PROTOCOL_VERSION,
                        "capabilities": {
                            "tools": { "listChanged": false },
                            "experimental": {
                                SCHEMA_AURA_COMPANION_V1: {
                                    "schema": SCHEMA_AURA_COMPANION_V1,
                                    "baseline_context_tokens": BASELINE_CONTEXT_TOKENS,
                                    "exclude_from_capture_required": true,
                                    "tv_tcp_v1_frames": ["0x11:state_tick", "0x12:jev_pre_judge", "0x13:action_stream_line"]
                                }
                            }
                        },
                        "serverInfo": {
                            "name": "prx-skydive-mcp",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                })
            }),
            "tools/list" => id.map(|req_id| {
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "tools": skydive_mcp_tool_descriptors()
                    }
                })
            }),
            "tools/call" => {
                let req_id = id?;
                let tool_name = params.get("name").and_then(Value::as_str).unwrap_or_default();
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let call_result = self.dispatch_mcp_tool(tool_name, &args);
                Some(match call_result {
                    Ok(payload) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned())
                            }],
                            "isError": false
                        }
                    }),
                    Err(err_msg) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": err_msg
                            }],
                            "isError": true
                        }
                    }),
                })
            }
            other => id.map(|req_id| {
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {
                        "code": -32601,
                        "message": format!("method not found: {other}")
                    }
                })
            }),
        }
    }

    fn dispatch_mcp_tool(&mut self, name: &str, args: &Value) -> Result<Value, String> {
        match name {
            "desktop_observe" => {
                // Optional validated `aura-companion/v1` envelope ingestion for direct Aura bridging.
                if let Some(env_val) = args.get("aura_envelope") {
                    let envelope: AuraEnvelope = serde_json::from_value(env_val.clone())
                        .map_err(|e| format!("invalid aura_envelope payload: {e}"))?;
                    envelope.validate().map_err(|e| e.to_string())?;
                    match envelope.payload {
                        AuraFramePayload::StateTickIngest {
                            tick,
                            app_bundle_id,
                            window_title,
                            secure_input_redacted,
                        } => {
                            self.controller.ingest_tick(&tick);
                            return Ok(json!({
                                "schema": envelope.schema,
                                "session_key": envelope.session_key,
                                "frame_rev": self.controller.current_frame_rev(),
                                "state": self.controller.state(),
                                "app_bundle_id": app_bundle_id,
                                "window_title": window_title,
                                "secure_input_redacted": secure_input_redacted,
                            }));
                        }
                        AuraFramePayload::SessionHandshake {
                            device_id,
                            scopes,
                            safety_mode,
                            baseline_context_tokens,
                        } => {
                            return Ok(json!({
                                "schema": envelope.schema,
                                "session_key": envelope.session_key,
                                "device_id": device_id,
                                "scopes": scopes,
                                "safety_mode": safety_mode,
                                "baseline_context_tokens": baseline_context_tokens,
                                "handshake_ok": true,
                            }));
                        }
                        other => {
                            return Ok(json!({
                                "schema": envelope.schema,
                                "session_key": envelope.session_key,
                                "frame_rev": self.controller.current_frame_rev(),
                                "validated_payload": other,
                            }));
                        }
                    }
                }
                // Optional inline snapshot ingestion for companion/fixture bridges.
                if let Some(snap_val) = args.get("snapshot") {
                    let snapshot: AxTreeSnapshot = serde_json::from_value(snap_val.clone())
                        .map_err(|e| format!("invalid snapshot payload: {e}"))?;
                    let audio_partial = args.get("audio_partial").and_then(Value::as_str).map(ToOwned::to_owned);
                    let t0_us = args
                        .get("six_clocks_t0_us")
                        .and_then(Value::as_u64)
                        .unwrap_or(snapshot.captured_at_us);
                    return self
                        .ingest_snapshot(&snapshot, audio_partial, t0_us)
                        .map_err(|e| e.to_string());
                }
                Ok(json!({
                    "frame_rev": self.controller.current_frame_rev(),
                    "state": self.controller.state(),
                    "mode": self.controller.mode(),
                    "snapshot": self.perception.last_snapshot(),
                    "last_delta": self.last_delta,
                }))
            }
            "desktop_act" => {
                let action_id = args
                    .get("action_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "missing non-empty 'action_id'".to_owned())?
                    .to_owned();
                let summary = args
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("mcp desktop action")
                    .to_owned();
                let risk_class: ActionRiskClass = match args.get("risk_class") {
                    Some(v) => serde_json::from_value(v.clone()).map_err(|e| format!("invalid 'risk_class': {e}"))?,
                    None => ActionRiskClass::BenignInteract,
                };
                let expected_frame_rev = args
                    .get("expected_frame_rev")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "missing required 'expected_frame_rev'".to_owned())?;
                let max_staleness_ms = args
                    .get("max_staleness_ms")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(500);
                let tick_age_ms = args.get("tick_age_ms").and_then(Value::as_u64).unwrap_or(0);
                let payload = args.get("payload").cloned().unwrap_or_else(|| json!({}));

                let action = ProposedControlAction {
                    action_id,
                    summary,
                    risk_class,
                    fence: EnvelopeFence {
                        expected_frame_rev,
                        max_staleness_ms,
                    },
                    payload,
                };
                let outcome = self
                    .controller
                    .submit_action(action, tick_age_ms, self.dispatcher.as_ref());
                Ok(serialize_action_outcome(&outcome, self.controller.state()))
            }
            "overlay_annotate" => {
                let exclude = args
                    .get("exclude_from_capture")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if !exclude {
                    return Err("overlay_annotate requires exclude_from_capture=true".to_owned());
                }
                let raw_list = args
                    .get("annotations")
                    .cloned()
                    .ok_or_else(|| "missing 'annotations' array".to_owned())?;
                let mut annotations: Vec<OverlayAnnotation> =
                    serde_json::from_value(raw_list).map_err(|e| format!("invalid 'annotations': {e}"))?;
                annotations.truncate(MAX_ACTIVE_OVERLAYS);
                let count = annotations.len();
                self.overlays = annotations;
                Ok(json!({
                    "ok": true,
                    "exclude_from_capture": true,
                    "active_overlays": count,
                }))
            }
            "session_status" => Ok(self.status_payload()),
            "session_resume" => {
                // MCP callers ALWAYS carry `ActorOrigin::Mcp` and are strictly forbidden from
                // bypassing physical takeover or resetting a latched kill switch.
                let err = match self.controller.state() {
                    super::safety::SkydiveRuntimeState::Killed => self.controller.reset_kill_switch(ActorOrigin::Mcp),
                    _ => self.controller.resume_after_takeover(ActorOrigin::Mcp),
                };
                match err {
                    Ok(()) => Ok(self.status_payload()),
                    Err(rejected) => Err(rejected.to_string()),
                }
            }
            "session_stop" => {
                let receipt = self.controller.trigger_kill_switch(ActorOrigin::Mcp);
                Ok(json!({
                    "stopped": true,
                    "state": self.controller.state(),
                    "receipt": receipt,
                }))
            }
            other => Err(format!("unknown skydive MCP tool `{other}`")),
        }
    }
}

fn serialize_action_outcome(outcome: &ActionOutcome, state: super::safety::SkydiveRuntimeState) -> Value {
    match outcome {
        ActionOutcome::Dispatched(receipt) => json!({
            "outcome": "dispatched",
            "state": state,
            "receipt": receipt,
        }),
        ActionOutcome::SimulatedOnly { mode, action_id } => json!({
            "outcome": "simulated_only",
            "mode": mode,
            "action_id": action_id,
            "state": state,
        }),
        ActionOutcome::AwaitingHumanConfirm { action_id } => json!({
            "outcome": "awaiting_human_confirm",
            "action_id": action_id,
            "requires_local_human": true,
            "state": state,
        }),
        ActionOutcome::DeniedByHuman { action_id } => json!({
            "outcome": "denied_by_human",
            "action_id": action_id,
            "state": state,
        }),
        ActionOutcome::RejectedStaleFence(violation) => json!({
            "outcome": "rejected_stale_fence",
            "violation": violation,
            "state": state,
        }),
        ActionOutcome::BlockedPhysicalTakeover => json!({
            "outcome": "blocked_physical_takeover",
            "state": state,
        }),
        ActionOutcome::BlockedKillSwitch => json!({
            "outcome": "blocked_kill_switch",
            "state": state,
        }),
        ActionOutcome::DispatchFailed(err) => json!({
            "outcome": "dispatch_failed",
            "error": err.to_string(),
            "state": state,
        }),
    }
}

/// Static MCP tool schemas exposed by `prx skydive mcp`.
#[must_use]
pub fn skydive_mcp_tool_descriptors() -> Value {
    json!([
        {
            "name": "desktop_observe",
            "description": "Observe the latest privacy-sanitized AXUIElement / ViewHierarchy snapshot and monotonic frame_rev.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "snapshot": { "type": "object" },
                    "audio_partial": { "type": "string" },
                    "six_clocks_t0_us": { "type": "integer", "minimum": 0 }
                }
            }
        },
        {
            "name": "desktop_act",
            "description": "Submit a fenced desktop/mobile action through PRX-Skydive safety checks (EnvelopeFence, mode isolation, destructive Confirm lock).",
            "inputSchema": {
                "type": "object",
                "required": ["action_id", "expected_frame_rev"],
                "properties": {
                    "action_id": { "type": "string" },
                    "summary": { "type": "string" },
                    "risk_class": { "type": "string", "enum": ["read_only", "benign_interact", "destructive"] },
                    "expected_frame_rev": { "type": "integer", "minimum": 0 },
                    "max_staleness_ms": { "type": "integer", "minimum": 1 },
                    "tick_age_ms": { "type": "integer", "minimum": 0 },
                    "payload": { "type": "object" }
                }
            }
        },
        {
            "name": "overlay_annotate",
            "description": "Update click-through HUD annotations (strictly excluded from screen capture).",
            "inputSchema": {
                "type": "object",
                "required": ["annotations"],
                "properties": {
                    "annotations": { "type": "array" },
                    "exclude_from_capture": { "type": "boolean", "default": true }
                }
            }
        },
        {
            "name": "session_status",
            "description": "Return PRX-Skydive safety state, active mode, current frame_rev, and Six-Clocks summary.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "session_resume",
            "description": "Attempt to resume after takeover or kill switch (always enforces local human provenance).",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "session_stop",
            "description": "Engage the <15ms instant kill switch, cancelling pending actions and latching Killed state.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

/// Serve bounded JSON-RPC 2.0 MCP lines from `reader` onto `writer`.
pub fn serve_stdio_loop<R: BufRead, W: Write>(
    session: &mut SkydiveEdgeSession,
    reader: &mut R,
    writer: &mut W,
) -> Result<()> {
    let mut raw_line = String::new();
    loop {
        raw_line.clear();
        let bytes = reader
            .take(MAX_MCP_LINE_BYTES_U64.saturating_add(1))
            .read_line(&mut raw_line)
            .context("failed reading MCP stdio line")?;
        if bytes == 0 {
            break;
        }
        if raw_line.len() > MAX_MCP_LINE_BYTES {
            let err_resp = json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32600, "message": "request exceeds 1 MiB line cap" }
            });
            writeln!(writer, "{err_resp}")?;
            writer.flush()?;
            continue;
        }
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("parse error: {err}") }
                });
                writeln!(writer, "{err_resp}")?;
                writer.flush()?;
                continue;
            }
        };
        if let Some(resp) = session.handle_jsonrpc_message(&parsed) {
            writeln!(writer, "{resp}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

/// Dispatch `prx skydive <subcommand>`.
pub fn handle_skydive_command(command: SkydiveCommands) -> Result<Option<String>> {
    match command {
        SkydiveCommands::Mcp { mode, telemetry_path } => {
            let mut session = SkydiveEdgeSession::new(
                ControlSafetyMode::from(mode),
                telemetry_path,
                Box::new(AuditOnlyDispatcher),
            );
            let stdin = io::stdin();
            let stdout = io::stdout();
            let mut reader = stdin.lock();
            let mut writer = stdout.lock();
            serve_stdio_loop(&mut session, &mut reader, &mut writer)?;
            Ok(None)
        }
        SkydiveCommands::ReplayTelemetry { path } => {
            let logger = SixClocksTelemetryLogger::new(path);
            let summary = logger.replay_summary()?;
            Ok(Some(serde_json::to_string_pretty(&summary)?))
        }
        SkydiveCommands::ProbeTvTcp {
            addr,
            model,
            frame_rev,
            timeout_secs,
        } => {
            let receipt = probe_tv_tcp_state_tick(
                &addr,
                &model,
                frame_rev,
                Duration::from_secs(timeout_secs.clamp(1, 120)),
            )?;
            Ok(Some(serde_json::to_string_pretty(&receipt)?))
        }
        SkydiveCommands::Status => {
            let payload = json!({
                "schema": super::aura_protocol::SCHEMA_AURA_COMPANION_V1,
                "mcp_protocol_version": SKYDIVE_MCP_PROTOCOL_VERSION,
                "kill_switch_budget_ms": super::safety::KILL_SWITCH_LATENCY_BUDGET_MS,
                "max_dirty_tiles_per_frame": super::perception::MAX_DIRTY_TILES_PER_FRAME,
                "baseline_context_tokens": crate::research::BASELINE_CONTEXT_TOKENS,
                "modes": ["dry_run", "guide", "background", "drive"],
                "tools": [
                    "desktop_observe",
                    "desktop_act",
                    "overlay_annotate",
                    "session_status",
                    "session_resume",
                    "session_stop"
                ]
            });
            Ok(Some(serde_json::to_string_pretty(&payload)?))
        }
    }
}
