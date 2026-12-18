//! Edge control safety state machine for `PRX-Skydive`:
//! - Fail-closed [`EnvelopeFence`] validation
//! - Physical takeover deadband (`-> Paused` immediately)
//! - Instant kill switch (`< 15 ms`, latched until local human reset)
//! - Unbypassable local human `Confirm` gate for destructive actions (model/MCP cannot self-confirm)
//! - Strict `DryRun` / `Guide` isolation (zero synthetic OS dispatch)

use std::time::Instant;

use serde::{Deserialize, Serialize};

use super::contracts::{
    ActionRiskClass, ActorOrigin, ControlDispatcher, ControlSafetyMode, DispatchError, DispatchReceipt, FenceViolation,
    ProposedControlAction, StateTick,
};

/// Upper latency budget (milliseconds) for triggering the instant kill switch.
pub const KILL_SWITCH_LATENCY_BUDGET_MS: u64 = 15;

/// Deterministic lifecycle state of the `PRX-Skydive` edge safety controller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkydiveRuntimeState {
    #[default]
    Idle,
    Observing,
    Reviewing,
    Executing,
    Paused,
    Killed,
}

/// Deadband parameters preventing micro-jitter from false-triggering physical takeover while
/// guaranteeing immediate pause on deliberate human pointer/keyboard input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalTakeoverDeadband {
    pub min_pointer_delta_px: u32,
    pub debounce_ms: u32,
}

impl Default for PhysicalTakeoverDeadband {
    fn default() -> Self {
        Self {
            min_pointer_delta_px: 12,
            debounce_ms: 40,
        }
    }
}

/// Physical human input event observed by the local OS hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PhysicalInputEvent {
    PointerMove { delta_px: u32, timestamp_ms: u64 },
    KeyPress { key_code: u32, timestamp_ms: u64 },
}

/// Human confirmation decision for a destructive action frozen in [`SkydiveRuntimeState::Reviewing`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmDecision {
    Approved,
    Denied,
}

/// Reason a confirmation or safety-reset attempt was rejected fail-closed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfirmRejected {
    #[error("self-confirm forbidden: actor `{actor:?}` cannot confirm destructive actions; local human required")]
    SelfConfirmForbidden { actor: ActorOrigin },
    #[error("no pending destructive action is currently frozen in Reviewing state")]
    NoPendingAction,
    #[error("confirmation action_id mismatch: expected `{expected}`, got `{actual}`")]
    ActionIdMismatch { expected: String, actual: String },
    #[error("controller state `{state:?}` does not allow confirmation")]
    InvalidState { state: SkydiveRuntimeState },
    #[error("confirmation proof failed fence validation: {0}")]
    Fence(#[from] FenceViolation),
    #[error("dispatch failed after confirmation: {0}")]
    Dispatch(#[from] DispatchError),
}

/// Non-forgable local human confirmation proof.
///
/// Can only be minted through [`HumanConfirmProof::issue_local_human`] with
/// [`ActorOrigin::LocalHuman`]; `Model`, `Mcp`, and `RemoteClient` origins are rejected fail-closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HumanConfirmProof {
    action_id: String,
    origin: ActorOrigin,
}

impl HumanConfirmProof {
    /// Mint a confirmation proof. Only [`ActorOrigin::LocalHuman`] is permitted; model/MCP
    /// callers attempting self-confirmation are rejected with [`ConfirmRejected::SelfConfirmForbidden`].
    pub fn issue_local_human(action_id: impl Into<String>, origin: ActorOrigin) -> Result<Self, ConfirmRejected> {
        if origin != ActorOrigin::LocalHuman {
            return Err(ConfirmRejected::SelfConfirmForbidden { actor: origin });
        }
        Ok(Self {
            action_id: action_id.into(),
            origin,
        })
    }

    #[must_use]
    pub fn action_id(&self) -> &str {
        &self.action_id
    }

    #[must_use]
    pub const fn origin(&self) -> ActorOrigin {
        self.origin
    }
}

/// Auditable receipt emitted when the instant kill switch is engaged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillSwitchReceipt {
    pub triggered_by: ActorOrigin,
    pub previous_state: SkydiveRuntimeState,
    pub cancelled_pending_action_id: Option<String>,
    pub elapsed_us: u64,
    pub within_budget: bool,
}

/// Outcome of submitting or confirming a [`ProposedControlAction`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionOutcome {
    Dispatched(DispatchReceipt),
    SimulatedOnly { mode: ControlSafetyMode, action_id: String },
    AwaitingHumanConfirm { action_id: String },
    DeniedByHuman { action_id: String },
    RejectedStaleFence(FenceViolation),
    BlockedPhysicalTakeover,
    BlockedKillSwitch,
    DispatchFailed(DispatchError),
}

/// Stateful safety controller enforcing all `PRX-Skydive` edge invariants.
#[derive(Debug)]
pub struct SkydiveSafetyController {
    mode: ControlSafetyMode,
    state: SkydiveRuntimeState,
    current_frame_rev: u64,
    deadband: PhysicalTakeoverDeadband,
    last_pointer_takeover_ms: Option<u64>,
    pending_review: Option<ProposedControlAction>,
}

impl SkydiveSafetyController {
    #[must_use]
    pub const fn new(mode: ControlSafetyMode, deadband: PhysicalTakeoverDeadband) -> Self {
        Self {
            mode,
            state: SkydiveRuntimeState::Idle,
            current_frame_rev: 0,
            deadband,
            last_pointer_takeover_ms: None,
            pending_review: None,
        }
    }

    #[must_use]
    pub const fn mode(&self) -> ControlSafetyMode {
        self.mode
    }

    #[must_use]
    pub const fn state(&self) -> SkydiveRuntimeState {
        self.state
    }

    #[must_use]
    pub const fn current_frame_rev(&self) -> u64 {
        self.current_frame_rev
    }

    #[must_use]
    pub fn pending_review_action_id(&self) -> Option<&str> {
        self.pending_review.as_ref().map(|a| a.action_id.as_str())
    }

    /// Update the live safety mode (blocked while `Killed`).
    pub fn set_mode(&mut self, mode: ControlSafetyMode) -> Result<(), ConfirmRejected> {
        if self.state == SkydiveRuntimeState::Killed {
            return Err(ConfirmRejected::InvalidState { state: self.state });
        }
        self.mode = mode;
        Ok(())
    }

    /// Ingest a perception [`StateTick`], advancing `current_frame_rev` monotonically.
    pub fn ingest_tick(&mut self, tick: &StateTick) {
        if tick.frame_rev >= self.current_frame_rev {
            self.current_frame_rev = tick.frame_rev;
        }
        if self.state == SkydiveRuntimeState::Idle {
            self.state = SkydiveRuntimeState::Observing;
        }
    }

    /// Handle a local physical input event. Returns `true` when physical takeover triggered
    /// an immediate transition to [`SkydiveRuntimeState::Paused`].
    pub fn on_physical_input(&mut self, event: PhysicalInputEvent) -> bool {
        if self.state == SkydiveRuntimeState::Killed {
            return false;
        }
        let triggered = match event {
            PhysicalInputEvent::KeyPress { timestamp_ms, .. } => {
                self.last_pointer_takeover_ms = Some(timestamp_ms);
                true
            }
            PhysicalInputEvent::PointerMove { delta_px, timestamp_ms } => {
                if delta_px < self.deadband.min_pointer_delta_px {
                    false
                } else {
                    let within_debounce = self
                        .last_pointer_takeover_ms
                        .is_some_and(|prev| timestamp_ms.saturating_sub(prev) < u64::from(self.deadband.debounce_ms));
                    self.last_pointer_takeover_ms = Some(timestamp_ms);
                    !within_debounce || self.state != SkydiveRuntimeState::Paused
                }
            }
        };
        if triggered {
            self.pending_review = None;
            self.state = SkydiveRuntimeState::Paused;
        }
        triggered
    }

    /// Resume from `Paused` (only permitted for [`ActorOrigin::LocalHuman`]).
    pub fn resume_after_takeover(&mut self, actor: ActorOrigin) -> Result<(), ConfirmRejected> {
        if actor != ActorOrigin::LocalHuman {
            return Err(ConfirmRejected::SelfConfirmForbidden { actor });
        }
        if self.state != SkydiveRuntimeState::Paused {
            return Err(ConfirmRejected::InvalidState { state: self.state });
        }
        self.state = SkydiveRuntimeState::Observing;
        Ok(())
    }

    /// Engage the instant kill switch (`< 15 ms`), cancelling any pending action and latching
    /// the controller in [`SkydiveRuntimeState::Killed`] until local human reset.
    pub fn trigger_kill_switch(&mut self, triggered_by: ActorOrigin) -> KillSwitchReceipt {
        let started = Instant::now();
        let previous_state = self.state;
        let cancelled_pending_action_id = self.pending_review.take().map(|a| a.action_id);
        self.state = SkydiveRuntimeState::Killed;
        let elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        KillSwitchReceipt {
            triggered_by,
            previous_state,
            cancelled_pending_action_id,
            elapsed_us,
            within_budget: elapsed_us <= KILL_SWITCH_LATENCY_BUDGET_MS.saturating_mul(1_000),
        }
    }

    /// Reset the latched kill switch (only permitted for [`ActorOrigin::LocalHuman`]).
    pub fn reset_kill_switch(&mut self, actor: ActorOrigin) -> Result<(), ConfirmRejected> {
        if actor != ActorOrigin::LocalHuman {
            return Err(ConfirmRejected::SelfConfirmForbidden { actor });
        }
        if self.state != SkydiveRuntimeState::Killed {
            return Err(ConfirmRejected::InvalidState { state: self.state });
        }
        self.pending_review = None;
        self.state = SkydiveRuntimeState::Observing;
        Ok(())
    }

    /// Submit a [`ProposedControlAction`] through the full safety boundary:
    /// KillSwitch -> PhysicalTakeover -> EnvelopeFence -> Mode isolation -> Destructive Confirm -> Dispatch.
    pub fn submit_action(
        &mut self,
        action: ProposedControlAction,
        tick_age_ms: u64,
        dispatcher: &dyn ControlDispatcher,
    ) -> ActionOutcome {
        if self.state == SkydiveRuntimeState::Killed {
            return ActionOutcome::BlockedKillSwitch;
        }
        if self.state == SkydiveRuntimeState::Paused {
            return ActionOutcome::BlockedPhysicalTakeover;
        }
        if let Err(violation) = action.fence.validate(self.current_frame_rev, tick_age_ms) {
            return ActionOutcome::RejectedStaleFence(violation);
        }
        if !self.mode.permits_os_dispatch() {
            return ActionOutcome::SimulatedOnly {
                mode: self.mode,
                action_id: action.action_id,
            };
        }
        if action.risk_class == ActionRiskClass::Destructive {
            let action_id = action.action_id.clone();
            self.pending_review = Some(action);
            self.state = SkydiveRuntimeState::Reviewing;
            return ActionOutcome::AwaitingHumanConfirm { action_id };
        }
        self.dispatch_checked(&action, dispatcher)
    }

    /// Resolve a destructive action currently frozen in [`SkydiveRuntimeState::Reviewing`] using an
    /// unbypassable [`HumanConfirmProof`].
    pub fn confirm_pending_action(
        &mut self,
        proof: &HumanConfirmProof,
        decision: ConfirmDecision,
        tick_age_ms: u64,
        dispatcher: &dyn ControlDispatcher,
    ) -> Result<ActionOutcome, ConfirmRejected> {
        if proof.origin() != ActorOrigin::LocalHuman {
            return Err(ConfirmRejected::SelfConfirmForbidden { actor: proof.origin() });
        }
        if self.state != SkydiveRuntimeState::Reviewing {
            return Err(ConfirmRejected::InvalidState { state: self.state });
        }
        let Some(pending) = self.pending_review.as_ref() else {
            return Err(ConfirmRejected::NoPendingAction);
        };
        if pending.action_id != proof.action_id() {
            return Err(ConfirmRejected::ActionIdMismatch {
                expected: pending.action_id.clone(),
                actual: proof.action_id().to_owned(),
            });
        }
        let pending = self.pending_review.take().ok_or(ConfirmRejected::NoPendingAction)?;
        if decision == ConfirmDecision::Denied {
            self.state = SkydiveRuntimeState::Observing;
            return Ok(ActionOutcome::DeniedByHuman {
                action_id: pending.action_id,
            });
        }
        if let Err(violation) = pending.fence.validate(self.current_frame_rev, tick_age_ms) {
            self.state = SkydiveRuntimeState::Observing;
            return Err(ConfirmRejected::Fence(violation));
        }
        if !self.mode.permits_os_dispatch() {
            self.state = SkydiveRuntimeState::Observing;
            return Ok(ActionOutcome::SimulatedOnly {
                mode: self.mode,
                action_id: pending.action_id,
            });
        }
        match self.dispatch_checked(&pending, dispatcher) {
            ActionOutcome::DispatchFailed(err) => Err(ConfirmRejected::Dispatch(err)),
            outcome => Ok(outcome),
        }
    }

    fn dispatch_checked(
        &mut self,
        action: &ProposedControlAction,
        dispatcher: &dyn ControlDispatcher,
    ) -> ActionOutcome {
        self.state = SkydiveRuntimeState::Executing;
        let result = dispatcher.dispatch_synthetic_os_event(action);
        self.state = SkydiveRuntimeState::Observing;
        match result {
            Ok(receipt) => ActionOutcome::Dispatched(receipt),
            Err(err) => ActionOutcome::DispatchFailed(err),
        }
    }
}
