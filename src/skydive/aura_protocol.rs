//! `aura-companion/v1` real-time interaction protocol contract bridging
//! `ramflux-ios` / `ramflux-android` -> Ramflux Aura desktop companion -> `PRX-Skydive` + `tv serve`.
//!
//! Aligned with:
//! - PRX Gateway `RfMessage` session-key grammar (`[A-Za-z0-9_-]{8,128}`, forbidding `console-` prefix)
//! - PRX `bridge_v1` JSON-RPC field naming (`session_key`, `client_message_id`, `deliver`, `approval_id`)
//! - `PRX-Skydive` fail-closed safety invariants (`EnvelopeFence`, physical takeover, kill switch,
//!   and unbypassable local human `Confirm` lock).

use serde::{Deserialize, Serialize};

use crate::decision_engine::prediction::tensvode::BoundedDecisionQueryKind;
use crate::research::BASELINE_CONTEXT_TOKENS;
use crate::research::joint_regression::SixClocksBreakdown;

use super::contracts::{ActionRiskClass, ActorOrigin, ControlSafetyMode, ProposedControlAction, StateTick};
use super::safety::{ConfirmDecision, ConfirmRejected, PhysicalInputEvent, SkydiveRuntimeState};

/// Canonical schema version for the Mobile -> Aura -> PRX + Tensvode wire contract.
pub const SCHEMA_AURA_COMPANION_V1: &str = "aura-companion/v1";

/// Minimum and maximum allowed length for caller-keyed Aura session keys (matches PRX Gateway).
pub const AURA_SESSION_KEY_MIN_LEN: usize = 8;
pub const AURA_SESSION_KEY_MAX_LEN: usize = 128;

/// Origin device class in the `Mobile -> Aura -> PRX + tv` chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompanionClientKind {
    Ios,
    Android,
    Desktop,
}

/// Explicit least-privilege capability scopes granted to a paired companion session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompanionScope {
    Voice,
    DesktopContext,
    SkydiveObserve,
    SkydiveAct,
    PrxAgent,
}

/// Session lifecycle state machine shared between Ramflux Aura and PRX-Skydive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompanionSessionState {
    #[default]
    Idle,
    Handshaking,
    Listening,
    Thinking,
    Speaking,
    ActionPendingConfirm,
    ExecutingAction,
    Interrupted,
    Paused,
    EmergencyStopped,
    Closed,
}

impl CompanionSessionState {
    /// Map the high-level companion session state onto PRX-Skydive's deterministic safety state.
    #[must_use]
    pub const fn to_skydive_state(self) -> SkydiveRuntimeState {
        match self {
            Self::Idle | Self::Handshaking | Self::Closed => SkydiveRuntimeState::Idle,
            Self::Listening | Self::Thinking | Self::Speaking => SkydiveRuntimeState::Observing,
            Self::ActionPendingConfirm => SkydiveRuntimeState::Reviewing,
            Self::ExecutingAction => SkydiveRuntimeState::Executing,
            Self::Interrupted | Self::Paused => SkydiveRuntimeState::Paused,
            Self::EmergencyStopped => SkydiveRuntimeState::Killed,
        }
    }

    /// Returns `true` if a state transition from `self` to `next` obeys the safety state machine.
    ///
    /// In particular, `EmergencyStopped` and `Paused` can NEVER jump directly to `ExecutingAction`;
    /// they may only transition to `Listening` (after explicit local human resume/reset) or `Closed`.
    #[must_use]
    pub const fn can_transition_to(self, next: Self) -> bool {
        if matches!(next, Self::EmergencyStopped | Self::Closed) {
            return true;
        }
        match self {
            Self::Idle => matches!(next, Self::Handshaking),
            Self::Handshaking => matches!(next, Self::Listening),
            Self::Listening => matches!(next, Self::Thinking | Self::Interrupted | Self::Paused),
            Self::Thinking => matches!(
                next,
                Self::Speaking
                    | Self::ActionPendingConfirm
                    | Self::ExecutingAction
                    | Self::Interrupted
                    | Self::Paused
                    | Self::Listening
            ),
            Self::Speaking => matches!(next, Self::Listening | Self::Interrupted | Self::Paused),
            Self::ActionPendingConfirm => {
                matches!(
                    next,
                    Self::ExecutingAction | Self::Listening | Self::Interrupted | Self::Paused
                )
            }
            Self::ExecutingAction => matches!(
                next,
                Self::Listening | Self::Speaking | Self::Interrupted | Self::Paused
            ),
            Self::Interrupted | Self::Paused | Self::EmergencyStopped => matches!(next, Self::Listening),
            Self::Closed => false,
        }
    }
}

/// Six-Clocks timing telemetry in integer microseconds as emitted by Aura media/control layers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SixClocksMicros {
    pub observation_us: u64,
    pub transport_us: u64,
    pub inference_us: u64,
    pub dispatch_us: u64,
    pub app_response_us: u64,
    pub feedback_us: u64,
}

impl SixClocksMicros {
    /// Convert integer microsecond timings into millisecond [`SixClocksBreakdown`] for PRX evidence.
    #[allow(clippy::cast_precision_loss)]
    #[must_use]
    pub fn to_breakdown_ms(self) -> SixClocksBreakdown {
        SixClocksBreakdown {
            observation_ms: (self.observation_us as f64) / 1_000.0,
            transport_ms: (self.transport_us as f64) / 1_000.0,
            inference_ms: (self.inference_us as f64) / 1_000.0,
            dispatch_ms: (self.dispatch_us as f64) / 1_000.0,
            app_response_ms: (self.app_response_us as f64) / 1_000.0,
            feedback_ms: (self.feedback_us as f64) / 1_000.0,
        }
    }

    /// Total closed-loop latency in microseconds.
    #[must_use]
    pub const fn total_us(self) -> u64 {
        self.observation_us
            .saturating_add(self.transport_us)
            .saturating_add(self.inference_us)
            .saturating_add(self.dispatch_us)
            .saturating_add(self.app_response_us)
            .saturating_add(self.feedback_us)
    }
}

/// Click-through desktop HUD annotation rendered by Aura and excluded from screen capture.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayAnnotation {
    pub annotation_id: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub label: String,
    pub style: String,
    pub ttl_ms: u32,
}

/// Typed `aura-companion/v1` wire payload.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuraFramePayload {
    /// Initial session capability & baseline context negotiation.
    SessionHandshake {
        device_id: String,
        scopes: Vec<CompanionScope>,
        safety_mode: ControlSafetyMode,
        baseline_context_tokens: u64,
    },
    /// Monotonic perception tick carrying sanitized AX/ViewHierarchy delta and dirty tiles.
    StateTickIngest {
        tick: StateTick,
        app_bundle_id: String,
        window_title: String,
        secure_input_redacted: bool,
    },
    /// System-1 fast pre-judgment request forwarded to `tv serve POST /v1/decisions`.
    JevPreJudgeRequest {
        request_id: String,
        query_kind: BoundedDecisionQueryKind,
        prompt: String,
        options: Vec<String>,
        act_min_confidence: f64,
    },
    /// Calibrated System-1 pre-judgment response returned to Aura.
    JevPreJudgeResponse {
        request_id: String,
        probs: Vec<f64>,
        best_index: usize,
        best_option: String,
        confidence: f64,
        entropy_nats: f64,
        should_abstain: bool,
        escalate_loops: bool,
        decision_ms: f64,
    },
    /// Proposed UI action fenced by `EnvelopeFence`.
    ActionProposal {
        action: ProposedControlAction,
        envelope_expires_ms: u32,
    },
    /// Non-bypassable confirmation challenge emitted for destructive actions.
    ConfirmChallenge {
        action_id: String,
        summary: String,
        risk_class: ActionRiskClass,
        confirm_nonce: String,
        requires_local_physical: bool,
    },
    /// Confirmation decision returning a challenge nonce and verified actor provenance.
    ConfirmResponse {
        action_id: String,
        confirm_nonce: String,
        decision: ConfirmDecision,
        origin: ActorOrigin,
    },
    /// Sub-20ms duplex barge-in interrupt mapped to `tv-tcp/v1 ControlInterrupt` and PRX run cancel.
    BargeInInterrupt {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    /// Physical desktop mouse/keyboard takeover event transitioning immediately to Paused.
    PhysicalTakeover { event: PhysicalInputEvent },
    /// Instant kill switch (`< 15 ms`, e.g., double-Esc) latching EmergencyStopped.
    EmergencyStop { triggered_by: ActorOrigin },
    /// Click-through HUD overlay directive (excluded from capture so it never poisons perception).
    OverlayAnnotate {
        annotations: Vec<OverlayAnnotation>,
        exclude_from_capture: bool,
    },
    /// Closed-loop Six-Clocks timing sample reported back for JSONL & `tv-evidence-v1` telemetry.
    TelemetryReport { six_clocks: SixClocksMicros },
}

/// Top-level versioned envelope exchanged between Ramflux Aura and PRX-Skydive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuraEnvelope {
    pub schema: String,
    pub session_key: String,
    pub client_kind: CompanionClientKind,
    pub frame_rev: u64,
    pub sent_at_us: u64,
    pub payload: AuraFramePayload,
}

/// Validation errors for `aura-companion/v1` protocol envelopes.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AuraProtocolError {
    #[error("unsupported aura protocol schema `{found}`, expected `{SCHEMA_AURA_COMPANION_V1}`")]
    UnsupportedSchema { found: String },
    #[error(
        "invalid companion session_key `{key}`: must be 8..=128 ASCII [A-Za-z0-9_-] chars and must not start with console-"
    )]
    InvalidSessionKey { key: String },
    #[error("handshake baseline_context_tokens={actual} is below required 1M baseline ({expected})")]
    ContextBaselineTooLow { actual: u64, expected: u64 },
    #[error("overlay annotations must set exclude_from_capture=true to avoid perception feedback loops")]
    OverlayCaptureExclusionRequired,
    #[error("confirm response rejected: {0}")]
    Confirm(#[from] ConfirmRejected),
}

/// Validate a caller-keyed Aura companion session key (`aura_mobile_{device_id}_{conv_id}`).
pub fn validate_companion_session_key(key: &str) -> Result<(), AuraProtocolError> {
    let valid_len = (AURA_SESSION_KEY_MIN_LEN..=AURA_SESSION_KEY_MAX_LEN).contains(&key.len());
    let valid_chars = key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let reserved = key.starts_with("console-");
    if valid_len && valid_chars && !reserved {
        Ok(())
    } else {
        Err(AuraProtocolError::InvalidSessionKey { key: key.to_owned() })
    }
}

/// Format a deterministic Aura mobile session key complying with PRX Gateway's caller-keyed grammar.
pub fn format_aura_mobile_session_key(device_id: &str, conv_id: &str) -> Result<String, AuraProtocolError> {
    let sanitize = |raw: &str| -> String {
        raw.chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect()
    };
    let dev = sanitize(device_id);
    let conv = sanitize(conv_id);
    let key = format!("aura_mobile_{dev}_{conv}");
    validate_companion_session_key(&key)?;
    Ok(key)
}

impl AuraEnvelope {
    /// Validate protocol schema, session key, and payload safety invariants fail-closed.
    pub fn validate(&self) -> Result<(), AuraProtocolError> {
        if self.schema != SCHEMA_AURA_COMPANION_V1 {
            return Err(AuraProtocolError::UnsupportedSchema {
                found: self.schema.clone(),
            });
        }
        validate_companion_session_key(&self.session_key)?;
        match &self.payload {
            AuraFramePayload::SessionHandshake {
                baseline_context_tokens,
                ..
            } => {
                if *baseline_context_tokens < BASELINE_CONTEXT_TOKENS {
                    return Err(AuraProtocolError::ContextBaselineTooLow {
                        actual: *baseline_context_tokens,
                        expected: BASELINE_CONTEXT_TOKENS,
                    });
                }
            }
            AuraFramePayload::OverlayAnnotate {
                exclude_from_capture, ..
            } => {
                if !*exclude_from_capture {
                    return Err(AuraProtocolError::OverlayCaptureExclusionRequired);
                }
            }
            AuraFramePayload::ConfirmResponse { origin, .. } if *origin != ActorOrigin::LocalHuman => {
                return Err(AuraProtocolError::Confirm(ConfirmRejected::SelfConfirmForbidden {
                    actor: *origin,
                }));
            }
            _ => {}
        }
        Ok(())
    }
}

/// Format a sanitized desktop/voice summary block suitable for `POST /api/sessions/{id}/message`
/// (`deliver: "context"` or `"turn"`) without adding unknown top-level keys to `RfMessage`.
#[must_use]
pub fn build_prx_context_sync_message(
    client_kind: CompanionClientKind,
    frame_rev: u64,
    app_name: &str,
    window_title: &str,
    summary_text: &str,
    six_clocks: Option<SixClocksMicros>,
) -> String {
    let client_label = match client_kind {
        CompanionClientKind::Ios => "ios",
        CompanionClientKind::Android => "android",
        CompanionClientKind::Desktop => "desktop",
    };
    let timing = six_clocks.map_or_else(
        || "n/a".to_owned(),
        |sc| {
            format!(
                "obs={}us tr={}us inf={}us disp={}us app={}us fb={}us",
                sc.observation_us, sc.transport_us, sc.inference_us, sc.dispatch_us, sc.app_response_us, sc.feedback_us
            )
        },
    );
    format!(
        "Aura Companion Context (client={client_label}, frame_rev={frame_rev}, app={}, window={}, six_clocks=[{timing}])\n{}",
        app_name.trim(),
        window_title.trim(),
        summary_text.trim()
    )
}
