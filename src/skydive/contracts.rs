//! Core perception, fencing, and action-dispatch contracts for `PRX-Skydive`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Reference to one dirty visual tile captured during a perception frame tick.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirtyTileRef {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub tile_sha256: String,
}

/// Canonical desktop/mobile perception tick delivered from the edge capture loop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateTick {
    pub frame_rev: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_partial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ax_tree_delta: Option<String>,
    #[serde(default)]
    pub dirty_tiles: Vec<DirtyTileRef>,
    /// Monotonic Six-Clocks T0 capture timestamp in microseconds.
    pub six_clocks_t0_us: u64,
}

/// Fail-closed coordinate/state revision fence attached to every proposed UI control action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvelopeFence {
    pub expected_frame_rev: u64,
    pub max_staleness_ms: u32,
}

/// Reason an [`EnvelopeFence`] rejected a proposed control action fail-closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FenceViolation {
    #[error("stale frame revision: expected frame_rev={expected}, current={actual}")]
    StaleFrameRevision { expected: u64, actual: u64 },
    #[error("observation staleness exceeded: age={actual_age_ms}ms > max_staleness_ms={max_staleness_ms}ms")]
    StalenessExceeded { max_staleness_ms: u32, actual_age_ms: u64 },
}

impl EnvelopeFence {
    /// Validate this fence against the live controller's `current_frame_rev` and `tick_age_ms`.
    /// Fails closed whenever `expected_frame_rev != current_frame_rev` or `tick_age_ms > max_staleness_ms`.
    pub const fn validate(self, current_frame_rev: u64, tick_age_ms: u64) -> Result<(), FenceViolation> {
        if self.expected_frame_rev != current_frame_rev {
            return Err(FenceViolation::StaleFrameRevision {
                expected: self.expected_frame_rev,
                actual: current_frame_rev,
            });
        }
        if tick_age_ms > self.max_staleness_ms as u64 {
            return Err(FenceViolation::StalenessExceeded {
                max_staleness_ms: self.max_staleness_ms,
                actual_age_ms: tick_age_ms,
            });
        }
        Ok(())
    }
}

/// Operating safety mode governing whether synthetic OS events may be dispatched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlSafetyMode {
    /// Observe and compute actions only; NEVER dispatches synthetic OS events.
    #[default]
    DryRun,
    /// Dispatches non-destructive actions in background/virtual surfaces; destructive actions require human Confirm.
    Background,
    /// Active foreground control; destructive actions require human Confirm and physical takeover pauses immediately.
    Drive,
    /// Visual guidance / overlay hints only; NEVER dispatches synthetic OS events.
    Guide,
}

impl ControlSafetyMode {
    /// Returns `true` only for modes permitted to emit synthetic OS input events.
    #[must_use]
    pub const fn permits_os_dispatch(self) -> bool {
        matches!(self, Self::Background | Self::Drive)
    }
}

/// Risk classification for a proposed UI control action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionRiskClass {
    ReadOnly,
    BenignInteract,
    Destructive,
}

/// Provenance of an actor requesting confirmation or safety reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorOrigin {
    /// Local physical human operator interacting with the native confirmation UI / hotkey.
    LocalHuman,
    /// Language model or agent runtime (forbidden from self-confirming destructive actions).
    Model,
    /// External or local MCP server/tool (forbidden from self-confirming destructive actions).
    Mcp,
    /// Remote network client (forbidden from bypassing local physical confirm gate).
    RemoteClient,
}

/// One proposed desktop/mobile control action bound to an [`EnvelopeFence`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedControlAction {
    pub action_id: String,
    pub summary: String,
    pub risk_class: ActionRiskClass,
    pub fence: EnvelopeFence,
    pub payload: Value,
}

/// Receipt emitted by a [`ControlDispatcher`] after executing a synthetic OS event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchReceipt {
    pub action_id: String,
    pub dispatched_frame_rev: u64,
    pub dispatch_ms: u64,
}

/// Error returned by a [`ControlDispatcher`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DispatchError {
    #[error("synthetic OS dispatch failed: {0}")]
    Failed(String),
}

/// Edge OS event injector trait (implemented by native macOS/Linux/Android backends or mock harnesses).
pub trait ControlDispatcher: Send + Sync {
    fn dispatch_synthetic_os_event(&self, action: &ProposedControlAction) -> Result<DispatchReceipt, DispatchError>;
}
