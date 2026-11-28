//! Tool approval routing for the chat dispatcher: the approval router, the TUI approval strategy, the
//! refusal notice and the tool-execution preparation.

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex as ParkingMutex;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::chat::action::Action;
use crate::tools::{
    ApprovalDenialCause, ApprovalStrategy, ToolApprovalDecision, ToolApprovalRequest, ToolExecutionCommand,
    ToolExecutionContext, ToolExecutionPermit, ToolExecutionPreparation,
};

// ─── ApprovalRouter (S3 T3-1) ─────────────────────────────────────────────────

/// **S3 T3-1**: tool approval request/response router.
///
/// Before running a tool that needs approval, the driver registers a `tool_id → oneshot::Sender<bool>`;
/// once the reducer has handled `Action::ToolApprovalReceived`, dispatcher_task calls
/// [`Self::resolve`] to hand the decision back to the driver blocked on the oneshot rx.
///
/// Design notes (Codex audit, recommended option B+D):
/// - one oneshot per request, naturally fire-and-forget and never consumed twice
/// - `Arc<ApprovalRouter>` shares ownership across spawn boundaries (driver / dispatcher_task)
/// - parking_lot Mutex: register/resolve are short synchronous operations, the lock is never held across await
/// - reject / timeout / cancel paths are all cleaned up by the driver itself (drop the oneshot tx)
///
/// Invariant: at most one foreground approval is pending at a time. Later requests fail closed at
/// once (`false` for a plain entry, `Denied(ConcurrentPending)` for a tool call); they never
/// override the human approval currently displayed/awaited.
#[derive(Default)]
pub struct ApprovalRouter {
    pending: ParkingMutex<std::collections::HashMap<String, PendingApproval>>,
    /// Tools the operator allowed for the rest of the chat session ("always").
    /// Each later call still mints its own single-use grant.
    session_allowlist: ParkingMutex<std::collections::HashSet<String>>,
}

/// A tool-call approval answer carried back to the chat approval strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolApprovalAnswer {
    /// The operator approved; `always` also allows the tool for the session.
    Approved { always: bool },
    /// The call was refused, with its typed cause.
    Denied(ApprovalDenialCause),
}

/// One waiting approval: a plain yes/no oneshot (rewind, diff-apply), or a
/// tool call's typed oneshot with the tool name an "always" decision allows
/// for the session.
enum PendingApproval {
    Plain(tokio::sync::oneshot::Sender<bool>),
    Tool {
        tx: tokio::sync::oneshot::Sender<ToolApprovalAnswer>,
        tool_name: String,
    },
}

impl PendingApproval {
    /// Answer with the operator's decision. `false` when the waiting side
    /// already went away.
    fn decide(self, approved: bool, always: bool) -> bool {
        match self {
            Self::Plain(tx) => tx.send(approved).is_ok(),
            Self::Tool { tx, .. } => tx
                .send(if approved {
                    ToolApprovalAnswer::Approved { always }
                } else {
                    ToolApprovalAnswer::Denied(ApprovalDenialCause::UserRejected)
                })
                .is_ok(),
        }
    }

    /// Fail closed without an operator answer. `false` when the waiting side
    /// already went away.
    fn deny(self, cause: ApprovalDenialCause) -> bool {
        match self {
            Self::Plain(tx) => tx.send(false).is_ok(),
            Self::Tool { tx, .. } => tx.send(ToolApprovalAnswer::Denied(cause)).is_ok(),
        }
    }
}

impl ApprovalRouter {
    /// Construct an empty router.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a pending approval on behalf of the driver (`tool_id`→`tx`).
    ///
    /// If any approval is already pending, the new request immediately fails closed (sends false on the
    /// new tx) and returns false; the caller must not render a second approval prompt.
    pub fn register(&self, tool_id: String, tx: tokio::sync::oneshot::Sender<bool>) -> bool {
        self.register_entry(tool_id, PendingApproval::Plain(tx))
    }

    /// Register a pending tool-call approval; an "always" decision for it
    /// allows `tool_name` for the rest of the session. A concurrent
    /// registration is answered `Denied(ConcurrentPending)` at once.
    pub fn register_tool(
        &self,
        tool_id: String,
        tool_name: String,
        tx: tokio::sync::oneshot::Sender<ToolApprovalAnswer>,
    ) -> bool {
        self.register_entry(tool_id, PendingApproval::Tool { tx, tool_name })
    }

    fn register_entry(&self, tool_id: String, entry: PendingApproval) -> bool {
        let mut guard = self.pending.lock();
        if !guard.is_empty() {
            let pending: usize = guard.len();
            tracing::warn!(
                tool_id = %crate::agent::diagnostics::text_class(&tool_id),
                pending,
                "ApprovalRouter::register: rejecting concurrent approval request"
            );
            drop(guard);
            if !entry.deny(ApprovalDenialCause::ConcurrentPending) {
                tracing::debug!("ApprovalRouter::register: concurrent requester already gone");
            }
            return false;
        }
        if guard.insert(tool_id.clone(), entry).is_some() {
            tracing::warn!(tool_id = %crate::agent::diagnostics::text_class(&tool_id), "ApprovalRouter::register: replacing existing pending tx");
        }
        true
    }

    /// True when any foreground approval is waiting for a decision.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        !self.pending.lock().is_empty()
    }

    /// True while `tool_id` still waits for a decision (not resolved, not
    /// cancelled with its turn).
    #[must_use]
    pub fn is_pending(&self, tool_id: &str) -> bool {
        self.pending.lock().contains_key(tool_id)
    }

    /// True when the operator allowed `tool_name` for the rest of the session.
    #[must_use]
    pub fn is_session_allowed(&self, tool_name: &str) -> bool {
        self.session_allowlist.lock().contains(tool_name)
    }

    /// Forget every session-wide allowance (a different chat session starts).
    pub fn clear_session_allowlist(&self) {
        self.session_allowlist.lock().clear();
    }

    /// Resolve every pending approval with one decision and return their ids.
    ///
    /// Used by session-switch cleanup to fail closed before swapping sessions:
    /// a refused tool call learns it was refused because of the switch.
    pub fn resolve_all(&self, approved: bool) -> Vec<String> {
        let pending = std::mem::take(&mut *self.pending.lock());
        let mut resolved = Vec::with_capacity(pending.len());
        for (tool_id, entry) in pending {
            let delivered = if approved {
                entry.decide(true, false)
            } else {
                entry.deny(ApprovalDenialCause::SessionSwitched)
            };
            if !delivered {
                tracing::debug!(tool_id = %crate::agent::diagnostics::text_class(&tool_id), "ApprovalRouter::resolve_all: rx already dropped");
            }
            resolved.push(tool_id);
        }
        resolved
    }

    /// Called by dispatcher_task: take the pending sender out and resolve the decision.
    ///
    /// Returns false when the `tool_id` is not found (driver already cleaned up on timeout / cancel path).
    pub fn resolve(&self, tool_id: &str, approved: bool) -> bool {
        self.resolve_decision(tool_id, approved, false)
    }

    /// Resolve with an optional "always": an approved tool-call decision with
    /// `always` also allows that tool for the rest of the session.
    pub fn resolve_decision(&self, tool_id: &str, approved: bool, always: bool) -> bool {
        let entry = self.pending.lock().remove(tool_id);
        let Some(entry) = entry else {
            tracing::debug!(tool_id = %crate::agent::diagnostics::text_class(&tool_id), "ApprovalRouter::resolve: no pending entry");
            return false;
        };
        if approved
            && always
            && let PendingApproval::Tool { tool_name, .. } = &entry
        {
            self.session_allowlist.lock().insert(tool_name.clone());
        }
        if !entry.decide(approved, always) {
            tracing::debug!(
                tool_id = %crate::agent::diagnostics::text_class(&tool_id),
                "ApprovalRouter::resolve: rx already dropped (driver cancelled)"
            );
        }
        true
    }

    /// Fail a pending approval closed without an operator answer: a tool
    /// entry receives `Denied(cause)`, a plain entry `false`.
    ///
    /// Returns false when the `tool_id` is not found.
    pub fn resolve_unanswered(&self, tool_id: &str, cause: ApprovalDenialCause) -> bool {
        let entry = self.pending.lock().remove(tool_id);
        let Some(entry) = entry else {
            tracing::debug!(tool_id = %crate::agent::diagnostics::text_class(&tool_id), "ApprovalRouter::resolve_unanswered: no pending entry");
            return false;
        };
        if !entry.deny(cause) {
            tracing::debug!(
                tool_id = %crate::agent::diagnostics::text_class(&tool_id),
                "ApprovalRouter::resolve_unanswered: rx already dropped (driver cancelled)"
            );
        }
        true
    }
}

/// Chat bridge for calls refused before approval: the reducer shows the
/// notice (TUI line, or stderr in line mode).
pub(super) struct ChatRefusalNotice {
    pub(super) task_id: Option<crate::chat::turn_scheduler::TurnTaskId>,
    pub(super) action_tx: mpsc::Sender<Action>,
}

#[async_trait]
impl crate::tools::execution::ToolRefusalNotice for ChatRefusalNotice {
    async fn refused(&self, operation_id: &str, tool: &str, text: &str) {
        if let Err(error) = self
            .action_tx
            .send(Action::ToolCallRefused {
                task_id: self.task_id,
                tool_id: operation_id.to_owned(),
                name: tool.to_owned(),
                reason: text.to_owned(),
            })
            .await
        {
            let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
            tracing::debug!(
                error_len,
                error_sha256,
                "tool call refusal notice not delivered: action channel closed"
            );
        }
    }
}

/// TUI bridge for the common tool-execution approval stage.
pub(super) struct ChatTuiApprovalStrategy {
    pub(super) task_id: Option<crate::chat::turn_scheduler::TurnTaskId>,
    pub(super) router: Arc<ApprovalRouter>,
    pub(super) action_tx: mpsc::Sender<Action>,
    pub(super) cancellation: CancellationToken,
    pub(super) policy: Arc<crate::security::SecurityPolicy>,
}

#[async_trait]
impl ApprovalStrategy for ChatTuiApprovalStrategy {
    async fn resolve(&self, request: ToolApprovalRequest) -> ToolApprovalDecision {
        // "Always" covers a tool, never a call the tool only accepts with its
        // own approval; each covered call still gets its own grant.
        if self.router.is_session_allowed(&request.descriptor.public_name)
            && !crate::security::approval_operation::requires_explicit_grant(
                &request.descriptor.public_name,
                &request.command.arguments,
            )
        {
            return self.approved(&request);
        }
        let tool_id = request.command.operation_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel::<ToolApprovalAnswer>();
        let registered = self
            .router
            .register_tool(tool_id.clone(), request.descriptor.public_name.clone(), tx);
        if registered
            && self
                .action_tx
                .send(Action::ToolApprovalRequested {
                    task_id: self.task_id,
                    tool_id: tool_id.clone(),
                    name: request.descriptor.public_name.clone(),
                    args: request.command.arguments.to_string(),
                })
                .await
                .is_err()
        {
            let _ = self
                .router
                .resolve_unanswered(&tool_id, ApprovalDenialCause::NoApprovalSurface);
        }

        let answer = tokio::select! {
            biased;
            () = self.cancellation.cancelled() => {
                let _ = self.router.resolve(&tool_id, false);
                return ToolApprovalDecision::Cancelled {
                    reason: "tool approval cancelled with the active turn".to_string(),
                };
            }
            result = rx => result.unwrap_or(ToolApprovalAnswer::Denied(ApprovalDenialCause::NoApprovalSurface)),
        };
        match answer {
            ToolApprovalAnswer::Approved { .. } => self.approved(&request),
            ToolApprovalAnswer::Denied(cause) => self.denied(&request, cause).await,
        }
    }
}

impl ChatTuiApprovalStrategy {
    /// A refused call: tell the operator which call was refused and why, then
    /// return the typed denial. Every cause the chat path produces has fixed
    /// text; a cause without one is named by its stable identifier.
    async fn denied(&self, request: &ToolApprovalRequest, cause: ApprovalDenialCause) -> ToolApprovalDecision {
        let reason = cause.fixed_reason().unwrap_or_else(|| cause.as_str()).to_string();
        if let Err(error) = self
            .action_tx
            .send(Action::ToolApprovalDenied {
                task_id: self.task_id,
                tool_id: request.command.operation_id.clone(),
                name: request.descriptor.public_name.clone(),
                cause,
                reason: reason.clone(),
            })
            .await
        {
            let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
            tracing::debug!(
                error_len,
                error_sha256,
                "tool approval denial notice not delivered: action channel closed"
            );
        }
        ToolApprovalDecision::Denied { cause, reason }
    }

    /// An approved call with its own single-use runtime grant.
    fn approved(&self, request: &ToolApprovalRequest) -> ToolApprovalDecision {
        let envelope = &request.context.envelope;
        let sender = envelope.sender.as_deref().unwrap_or("unknown");
        let channel = envelope.channel.as_deref().unwrap_or("unknown");
        let scope = crate::agent::turn_contracts::ScopeContext {
            policy: self.policy.as_ref(),
            sender,
            channel,
            chat_type: &request.context.chat_type,
            chat_id: &request.context.chat_id,
            session_key: Some(&envelope.session_key),
            owner_id: envelope.owner_id.as_deref(),
            owner_isolated: envelope.owner_isolated,
            topic_id: envelope.topic_id.as_deref(),
            task_id: envelope.task_id.as_deref(),
            source_message_event_id: envelope.source_message_event_id.as_deref(),
            config_generation_id: envelope.config_generation_id,
            config_source_revision: envelope.config_source_revision.as_deref(),
        };
        let runtime_grant = crate::agent::execution_policy::runtime_approval_grant_for_call(
            &request.descriptor.public_name,
            &request.command.arguments,
            Some(&scope),
            request
                .context
                .approval_ledger
                .as_ref()
                .map(|ledger| ledger.catalog.as_ref()),
        )
        .and_then(|grant| match serde_json::to_value(grant) {
            Ok(value) => Some(value),
            Err(error) => {
                let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
                tracing::error!(tool = %crate::agent::diagnostics::ToolName::descriptor(&request.descriptor), error_len, error_sha256, "failed to serialize runtime approval grant");
                None
            }
        });
        ToolApprovalDecision::Approved {
            runtime_approval_granted: true,
            runtime_grant,
        }
    }
}

/// Chat's UI readiness check is the concrete execution-preparation adapter. It
/// preserves the existing invariant that `ToolStarted` is visible only after
/// policy/approval and before the raw tool future begins.
pub(super) struct ChatToolExecutionPreparation {
    pub(super) task_id: Option<crate::chat::turn_scheduler::TurnTaskId>,
    pub(super) action_tx: mpsc::Sender<Action>,
}

#[async_trait]
impl ToolExecutionPreparation for ChatToolExecutionPreparation {
    async fn prepare(
        &self,
        descriptor: &crate::tools::ToolDescriptor,
        command: &ToolExecutionCommand,
        _context: &ToolExecutionContext,
    ) -> Result<ToolExecutionPermit, String> {
        self.action_tx
            .send(Action::ToolStarted {
                task_id: self.task_id,
                sequence: None,
                tool_call_id: Some(command.operation_id.clone()),
                name: descriptor.public_name.clone(),
                args: command.arguments.to_string(),
            })
            .await
            .map_err(|_| "chat action channel closed before tool execution".to_string())?;
        Ok(ToolExecutionPermit {
            strategy: "chat_dispatch_ready".to_string(),
        })
    }
}
