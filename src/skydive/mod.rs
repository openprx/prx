//! Decoupled `PRX-Skydive` edge control contract (media/safety boundary).
//!
//! Provides typed perception ticks ([`StateTick`]), fail-closed coordinate fencing
//! ([`EnvelopeFence`]), control safety modes ([`ControlSafetyMode`]), physical takeover deadband,
//! instant kill switch (`< 15 ms`), unbypassable local human `Confirm` gate for destructive
//! actions, and [`SixClocksTelemetryLogger`] JSONL replay aggregation.
//!
//! Deliberately decoupled from `tensvode` core and free of WebRTC/ICE/DTLS/SRTP transport bloat.

pub mod aura_protocol;
pub mod contracts;
pub mod mcp_bridge;
pub mod perception;
pub mod safety;
pub mod telemetry;
pub mod tv_tcp;

#[cfg(test)]
mod edge_tests;
#[cfg(test)]
mod tests;

pub use aura_protocol::{
    AuraEnvelope, AuraFramePayload, AuraProtocolError, CompanionClientKind, CompanionScope, CompanionSessionState,
    OverlayAnnotation, SCHEMA_AURA_COMPANION_V1, SixClocksMicros, build_prx_context_sync_message,
    format_aura_mobile_session_key, validate_companion_session_key,
};
pub use contracts::{
    ActionRiskClass, ActorOrigin, ControlDispatcher, ControlSafetyMode, DirtyTileRef, DispatchError, DispatchReceipt,
    EnvelopeFence, FenceViolation, ProposedControlAction, StateTick,
};
pub use mcp_bridge::{
    AuditOnlyDispatcher, CliSkydiveMode, MAX_MCP_LINE_BYTES, SKYDIVE_MCP_PROTOCOL_VERSION, SkydiveCommands,
    SkydiveEdgeSession, handle_skydive_command, serve_stdio_loop, skydive_mcp_tool_descriptors,
};
pub use perception::{
    AxElementNode, AxPrivacyFilter, AxTreeDelta, AxTreeSnapshot, DirtyTileConfig, DirtyTileTracker,
    MAX_AX_ELEMENTS_PER_SNAPSHOT, MAX_DIRTY_TILES_PER_FRAME, MobileViewNode, PerceptionPipeline,
    PerceptionPrivacyError, RawTileFrame, SECURE_INPUT_REDACTED_PLACEHOLDER, SanitizedAxSnapshot, ScreenRect,
};
pub use safety::{
    ActionOutcome, ConfirmDecision, ConfirmRejected, HumanConfirmProof, KILL_SWITCH_LATENCY_BUDGET_MS,
    KillSwitchReceipt, PhysicalInputEvent, PhysicalTakeoverDeadband, SkydiveRuntimeState, SkydiveSafetyController,
};
pub use telemetry::{SixClocksSample, SixClocksTelemetryLogger, SixClocksTelemetrySummary};
pub use tv_tcp::{
    MAX_TV_TCP_PAYLOAD_BYTES, TV_TCP_HEADER_BYTES, TV_TCP_MAGIC, TV_TCP_VERSION, TvTcpFrame, TvTcpFrameKind,
    TvTcpHeader, TvTcpRoundTripReceipt, probe_tv_tcp_state_tick,
};
