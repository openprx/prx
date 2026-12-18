//! Decoupled `PRX-Skydive` edge control contract (media/safety boundary).
//!
//! Provides typed perception ticks ([`StateTick`]), fail-closed coordinate fencing
//! ([`EnvelopeFence`]), control safety modes ([`ControlSafetyMode`]), physical takeover deadband,
//! instant kill switch (`< 15 ms`), unbypassable local human `Confirm` gate for destructive
//! actions, and [`SixClocksTelemetryLogger`] JSONL replay aggregation.
//!
//! Deliberately decoupled from `tensvode` core and free of WebRTC/ICE/DTLS/SRTP transport bloat.

pub mod contracts;
pub mod safety;
pub mod telemetry;

#[cfg(test)]
mod tests;

pub use contracts::{
    ActionRiskClass, ActorOrigin, ControlDispatcher, ControlSafetyMode, DirtyTileRef, DispatchError, DispatchReceipt,
    EnvelopeFence, FenceViolation, ProposedControlAction, StateTick,
};
pub use safety::{
    ActionOutcome, ConfirmDecision, ConfirmRejected, HumanConfirmProof, KILL_SWITCH_LATENCY_BUDGET_MS,
    KillSwitchReceipt, PhysicalInputEvent, PhysicalTakeoverDeadband, SkydiveRuntimeState, SkydiveSafetyController,
};
pub use telemetry::{SixClocksSample, SixClocksTelemetryLogger, SixClocksTelemetrySummary};
