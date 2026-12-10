//! Serializable health, activity, and readiness payloads for process components.

use serde::Serialize;
use std::collections::BTreeMap;
use std::ops::Not;

/// Coarse lifecycle state reported by a supervised daemon or runtime subsystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentState {
    Starting,
    Ready,
    Degraded,
    Failed,
    Disabled,
    Stopping,
    Stopped,
}

impl ComponentState {
    /// Legacy string token kept for `daemon_state.json` and doctor output consumers.
    #[must_use]
    pub(super) const fn status_token(self) -> &'static str {
        match self {
            Self::Ready => "ok",
            Self::Failed => "error",
            Self::Starting => "starting",
            Self::Degraded => "degraded",
            Self::Disabled => "disabled",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
        }
    }

    /// Default diagnostic text when a non-ready component carries no explicit error string.
    #[must_use]
    pub(super) const fn default_issue_reason(self) -> &'static str {
        match self {
            Self::Starting => "component has not acknowledged readiness",
            Self::Disabled => "required component is disabled",
            Self::Stopping | Self::Stopped => "component is not running",
            Self::Degraded => "component readiness is degraded",
            Self::Failed => "component failed",
            Self::Ready => "component readiness signal is stale",
        }
    }
}

/// Descriptive traffic-cadence telemetry attached by channel supervisors.
///
/// Activity fields are strictly observational and never trigger restarts or timeouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ComponentActivity {
    pub liveness: &'static str,
    pub idle_seconds: u64,
    pub stall_threshold_seconds: Option<u64>,
    pub stalled: bool,
    pub last_inbound_seconds_ago: Option<u64>,
    pub last_outbound_seconds_ago: Option<u64>,
    pub last_upstream_seconds_ago: Option<u64>,
}

/// Snapshot of a single registered component's state, freshness, and error history.
#[derive(Debug, Clone, Serialize)]
pub struct ComponentHealth {
    pub state: ComponentState,
    pub status: String,
    pub owner: String,
    pub required: bool,
    pub freshness_ttl_seconds: u64,
    pub fresh: bool,
    pub updated_at: String,
    pub last_ok: Option<String>,
    pub last_error: Option<String>,
    pub restart_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<ComponentActivity>,
    #[serde(skip_serializing_if = "Not::not")]
    pub advisory: bool,
}

/// Process-level health snapshot serialized by `/health` and `daemon_state.json`.
#[derive(Debug, Clone, Serialize)]
pub struct HealthSnapshot {
    pub pid: u32,
    pub updated_at: String,
    pub uptime_seconds: u64,
    pub components: BTreeMap<String, ComponentHealth>,
}

/// Individual blocking condition surfaced in a [`ReadinessReport`].
#[derive(Debug, Clone, Serialize)]
pub struct ReadinessIssue {
    pub component: String,
    pub owner: String,
    pub state: ComponentState,
    pub summary: String,
}

/// Aggregated readiness evaluation computed from a [`HealthSnapshot`].
#[derive(Debug, Clone, Serialize)]
pub struct ReadinessReport {
    pub ready: bool,
    pub status: &'static str,
    pub required_components: usize,
    pub ready_components: usize,
    pub issues: Vec<ReadinessIssue>,
}
