//! Supervised approval over the bridge.
//!
//! Every ask of a bridge turn comes here, whether the host's `supervised`
//! hello or PRX's own supervised level raised it; a call at Full never asks
//! and puts nothing on the wire. The gate sends `approval.request` with
//! redacted arguments and the SHA-256 of the canonical full arguments, then
//! waits for `approval.decision`: until `expires_at_ms` when an expiry is
//! set, otherwise without expiry. The wait
//! also ends when the turn is cancelled or the bridge connection is lost.
//! Chat text is never a decision. When the ask ends while its turn goes on
//! (a host decision, PRX's own deadline, or the host refusing the request),
//! the gate sends `approval.resolved` before the tool runs or is refused.

use super::protocol::{self, ApprovalDecisionKind, ApprovalOutcomeKind, ApprovalRequestParams, ApprovalResolvedParams};
use super::rpc::{RpcFailure, RpcHub};
use super::socket::unix_ms;
use crate::agent::turn_contracts::{ApprovalDecision, ApprovalResolver};
use crate::approval::{ApprovalRequest, ApprovalRisk};
use crate::channels::rich_turn;
use async_trait::async_trait;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Approved,
    Denied,
    Expired,
    Cancelled,
}

impl ApprovalOutcome {
    const fn wire(self) -> ApprovalOutcomeKind {
        match self {
            Self::Approved => ApprovalOutcomeKind::Approved,
            Self::Denied => ApprovalOutcomeKind::Denied,
            Self::Expired => ApprovalOutcomeKind::Expired,
            Self::Cancelled => ApprovalOutcomeKind::Cancelled,
        }
    }
}

/// Waits for `approval.decision` and implements [`ApprovalResolver`].
struct Pending {
    sender: super::super::rich::Sender,
    conversation: String,
    tx: oneshot::Sender<ApprovalOutcome>,
}

pub struct ApprovalGate {
    rpc: Arc<RpcHub>,
    /// Operator expiry of a pending decision. `None` waits without expiry.
    wait_ms: Option<u64>,
    waiters: Mutex<HashMap<String, Pending>>,
    senders: Mutex<HashMap<String, super::super::rich::Sender>>,
}

impl ApprovalGate {
    #[must_use]
    pub fn new(rpc: Arc<RpcHub>, wait_ms: Option<u64>) -> Arc<Self> {
        Arc::new(Self {
            rpc,
            wait_ms: wait_ms.map(|ms| ms.max(1)),
            waiters: Mutex::new(HashMap::new()),
            senders: Mutex::new(HashMap::new()),
        })
    }

    pub fn bind_sender(&self, turn: &str, sender: super::super::rich::Sender) {
        self.senders.lock().insert(turn.to_owned(), sender);
    }
    pub fn unbind_sender(&self, turn: &str) {
        self.senders.lock().remove(turn);
    }

    /// Only the host's explicit decision from the initiating principal in this
    /// conversation can resolve the outstanding request. The deciding device
    /// may differ from the one that started the turn.
    pub fn decide(
        &self,
        approval_id: &str,
        decision: ApprovalDecisionKind,
        conversation: &str,
        sender: &super::super::rich::Sender,
    ) -> bool {
        let mut waiters = self.waiters.lock();
        let Some(pending) = waiters.get(approval_id) else {
            return false;
        };
        if pending.conversation != conversation
            || pending.sender.principal_id != sender.principal_id
            || sender.kind != super::super::rich::SenderKind::Human
            || sender.trust != super::super::rich::Trust::Verified
        {
            return false;
        }
        let Some(pending) = waiters.remove(approval_id) else {
            return false;
        };
        drop(waiters);
        let outcome = match decision {
            ApprovalDecisionKind::Approved => ApprovalOutcome::Approved,
            ApprovalDecisionKind::Denied => ApprovalOutcome::Denied,
            ApprovalDecisionKind::Expired => ApprovalOutcome::Expired,
        };
        pending.tx.send(outcome).is_ok()
    }

    /// Resolve one tool call to the four-way bridge outcome.
    ///
    /// Tool dispatch reaches this only for a real ask: a call at Full never
    /// asks, so nothing is put on the wire. An ask that PRX's own supervised
    /// level raises while the host says `full` is asked here too; answering
    /// it from the host's mode would grant what the operator asked to review.
    pub async fn resolve_outcome(&self, request: &ApprovalRequest) -> ApprovalOutcome {
        let Some(active) = rich_turn::active_turn() else {
            tracing::warn!("ramflux approval refused because no turn is active");
            return ApprovalOutcome::Cancelled;
        };
        let turn = (active.conversation_id, active.turn_id);
        let Some(sender) = self.senders.lock().get(&turn.1).cloned() else {
            tracing::warn!("ramflux approval has no bound initiating sender");
            return ApprovalOutcome::Cancelled;
        };
        let approval_id = Uuid::new_v4().to_string();
        let expires_at_ms = request
            .expires_at_ms
            .or_else(|| self.wait_ms.map(|wait| unix_ms().saturating_add(wait)));
        let args_hash = match request.args_hash.clone() {
            Some(hash) => hash,
            None => match protocol::args_hash(&request.arguments) {
                Ok(hash) => hash,
                Err(error) => {
                    tracing::warn!(error = %error, "ramflux approval could not hash arguments");
                    return ApprovalOutcome::Cancelled;
                }
            },
        };
        let mut redacted = request.arguments.clone();
        crate::security::redaction::redact_json_value(&mut redacted);
        let risk = risk_label(request.risk);
        let params = ApprovalRequestParams {
            conversation_id: &turn.0,
            turn_id: &turn.1,
            approval_id: &approval_id,
            tool_name: &request.tool_name,
            arguments_redacted: &redacted,
            args_hash: &args_hash,
            risk,
            expires_at_ms,
            rationale: None,
        };
        let payload = match serde_json::to_value(&params) {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(error = %error, "ramflux approval payload could not be encoded");
                return ApprovalOutcome::Cancelled;
            }
        };
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().insert(
            approval_id.clone(),
            Pending {
                sender,
                conversation: turn.0.clone(),
                tx,
            },
        );
        let mut guard = WaiterGuard {
            gate: self,
            id: approval_id.clone(),
            armed: true,
        };
        let status = super::super::rich::TurnStatus {
            conversation_id: turn.0.clone(),
            turn_id: turn.1.clone(),
            state: super::super::rich::TurnState::AwaitingApproval,
            error: None,
            approval_id: Some(approval_id.clone()),
        };
        if let Err(error) = super::outbound::send_status(&self.rpc, &status).await {
            tracing::warn!(%error, "ramflux approval status was not sent");
            return ApprovalOutcome::Cancelled;
        }
        let ack = self.rpc.request(protocol::METHOD_APPROVAL_REQUEST, &payload).await;
        if let Err(error) = ack {
            tracing::warn!(error = %error, approval_id = %approval_id, "approval.request was not sent");
            // Only the host's error answer closes the ask with a frame; a lost
            // connection or a cancelled turn is closed by the terminal status.
            if matches!(error, RpcFailure::Remote { .. }) {
                self.post_resolved(
                    &turn,
                    &approval_id,
                    ApprovalOutcome::Cancelled,
                    protocol::APPROVAL_REASON_REQUEST_REFUSED,
                )
                .await;
            }
            return ApprovalOutcome::Cancelled;
        }
        // Only `decide` sends on the waiter, so a received outcome is always
        // the host's accepted decision.
        let (outcome, reason) = match expires_at_ms {
            Some(expires_at_ms) => {
                let remaining = expires_at_ms.saturating_sub(unix_ms());
                match tokio::time::timeout(Duration::from_millis(remaining.max(1)), rx).await {
                    Ok(Ok(outcome)) => (outcome, Some(protocol::APPROVAL_REASON_HOST_DECISION)),
                    Ok(Err(_)) => (ApprovalOutcome::Cancelled, None),
                    Err(_) => (ApprovalOutcome::Expired, Some(protocol::APPROVAL_REASON_DEADLINE)),
                }
            }
            // No expiry: the decision, the turn's cancellation (which drops
            // this future) or the end of the gate ends the wait.
            None => rx.await.map_or((ApprovalOutcome::Cancelled, None), |outcome| {
                (outcome, Some(protocol::APPROVAL_REASON_HOST_DECISION))
            }),
        };
        guard.armed = false;
        self.waiters.lock().remove(&approval_id);
        if let Some(reason) = reason {
            self.post_resolved(&turn, &approval_id, outcome, reason).await;
        }
        outcome
    }

    /// Write `approval.resolved` in order without waiting for its answer. A
    /// failure is logged without content and does not change the outcome.
    async fn post_resolved(
        &self,
        turn: &(String, String),
        approval_id: &str,
        outcome: ApprovalOutcome,
        reason: &'static str,
    ) {
        let params = ApprovalResolvedParams {
            conversation_id: &turn.0,
            turn_id: &turn.1,
            approval_id,
            outcome: outcome.wire(),
            reason,
        };
        let mut value = match serde_json::to_value(&params) {
            Ok(value) => value,
            Err(error) => {
                tracing::debug!(%error, "approval.resolved could not be encoded");
                return;
            }
        };
        self.rpc.turn_ids.translate(&mut value);
        if let Err(error) = self
            .rpc
            .post_as(protocol::METHOD_APPROVAL_RESOLVED, &value, &turn.1)
            .await
        {
            tracing::debug!(%error, "approval.resolved was not sent");
        }
    }
}

/// Removes the waiter if the resolve future is dropped before a decision.
struct WaiterGuard<'a> {
    gate: &'a ApprovalGate,
    id: String,
    armed: bool,
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.gate.waiters.lock().remove(&self.id);
        }
    }
}

#[async_trait]
impl ApprovalResolver for ApprovalGate {
    async fn resolve(&self, request: &ApprovalRequest, _channel: &str) -> ApprovalDecision {
        match self.resolve_outcome(request).await {
            ApprovalOutcome::Approved => ApprovalDecision::Grant,
            ApprovalOutcome::Denied => ApprovalDecision::Refused { reason: DENIED_TEXT },
            ApprovalOutcome::Expired => ApprovalDecision::Refused { reason: EXPIRED_TEXT },
            ApprovalOutcome::Cancelled => ApprovalDecision::Refused { reason: REFUSED_TEXT },
        }
    }
}

// What the model reads for a call that did not run, one text per outcome, so
// it can tell the user which one happened. The texts avoid the wording the
// tool loop counts as an unrecoverable refusal ("approval denied", "not
// allowed", ...): a denial is an answer the model works with, and the turn
// goes on however many calls are denied.

/// The user answered no.
const DENIED_TEXT: &str = "the user declined this call when asked to approve it";
/// No decision came in time (the host's expiry or PRX's deadline).
const EXPIRED_TEXT: &str = "the approval request expired before the user answered";
/// The host refused the approval request, so nobody was asked.
const REFUSED_TEXT: &str = "the host refused the approval request, so the user was not asked";

const fn risk_label(risk: Option<ApprovalRisk>) -> &'static str {
    match risk {
        Some(ApprovalRisk::Low) => "low",
        Some(ApprovalRisk::High) => "high",
        Some(ApprovalRisk::Medium) | None => "medium",
    }
}
