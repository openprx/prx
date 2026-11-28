//! Live rf approve-and-continue. Keys and grants remain owned by the exact-call ledger.
use crate::agent::live_frames::{LiveFrameSink, LiveTurn};
use crate::runtime::envelope::RuntimeEnvelope;
use crate::security::approval_ledger::{
    keys::{ApprovalAuthority, RunCallAuthority},
    run_call::{ApprovalLedgerPort, PendingCall, RfAuto, RfPending},
    strategy::ExecutionApprovalLedger,
};
use crate::security::tool_approvals::{AllowanceScope, SessionAllowances};
use crate::tools::{ToolApprovalDecision, ToolApprovalRequest};
use anyhow::Context;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    Approved,
    Denied,
    Expired,
    Cancelled,
}
impl Decision {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
        }
    }
}
/// The scope a client gave with an approved decision.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Once,
    Session,
}
impl Scope {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Session => "session",
        }
    }
}

/// The single outcome of one pending approval: the decision and, for an
/// approved one, how it was given (a client's answer, or a session allowance).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Outcome {
    decision: Decision,
    scope: Option<Scope>,
    auto: bool,
}
impl Outcome {
    const fn plain(decision: Decision) -> Self {
        Self {
            decision,
            scope: None,
            auto: false,
        }
    }
    /// Approved by the session allowance of the call's root session.
    const fn auto() -> Self {
        Self {
            decision: Decision::Approved,
            scope: None,
            auto: true,
        }
    }
    fn answer(self, id: &str, run_id: &str) -> Value {
        let mut value = json!({"approval_id":id,"run_id":run_id,"decision":self.decision.as_str()});
        if let Some(object) = value.as_object_mut() {
            if let Some(scope) = self.scope {
                object.insert("scope".into(), scope.as_str().into());
            }
            if self.auto {
                object.insert("auto".into(), "session".into());
            }
        }
        value
    }
}

/// The allowance scope and tool of an rf pending call, from its server-side
/// root only.
fn allowance_of(pending: &PendingCall) -> Option<(AllowanceScope, &str)> {
    let rf = pending.rf.as_ref()?;
    Some((
        AllowanceScope {
            owner: pending.subject().owner_id.clone(),
            session: rf.root_session.clone(),
            agent: rf.agent.clone(),
            incarnation: rf.incarnation.clone(),
        },
        rf.tool.as_str(),
    ))
}

#[derive(Default)]
pub struct ApprovalHub {
    entries: Mutex<HashMap<String, Arc<Entry>>>,
    allowances: Arc<SessionAllowances>,
}
impl ApprovalHub {
    pub(crate) fn root_view(
        &self,
        owner: &str,
        session: &str,
        id: &str,
    ) -> Option<crate::security::approval_ledger::view::DecisionApprovalView> {
        let entries = self.entries.lock();
        let entry = entries.get(id)?;
        let root = entry.pending.rf.as_ref()?;
        if entry.pending.subject().owner_id != owner || root.root_session != session {
            return None;
        }
        let mut view = entry.pending.view();
        view.tool = Some(root.tool.clone());
        Some(view)
    }

    /// Ends the session allowances `owner` holds in root session `session`
    /// (history erase). Only allowances: pending approvals keep their own
    /// lifecycle. Idempotent and infallible, so it never fails the erase.
    pub(crate) fn end_session_allowances(&self, owner: &str, session: &str) {
        self.allowances.end_session(owner, session);
    }

    /// Ends every session allowance `owner` holds for `agent` (agent purge);
    /// other agents' and other owners' allowances stay.
    pub(crate) fn end_agent_allowances(&self, owner: &str, agent: &str) {
        self.allowances.end_agent(owner, agent);
    }
}

struct Entry {
    ledger: ExecutionApprovalLedger,
    pending: PendingCall,
    claimed: AtomicBool,
    outcome: watch::Sender<Option<Outcome>>,
    cancel: CancellationToken,
    allowances: Arc<SessionAllowances>,
}
impl Entry {
    fn port(&self) -> anyhow::Result<ApprovalLedgerPort<'_>> {
        Ok(ApprovalLedgerPort {
            memory: &self.ledger.memory,
            state_key: &self.ledger.state_key,
            workspace: &self.ledger.workspace,
            keyring: crate::acl::approval_grant::WitnessKeyring::global()?,
        })
    }
    fn session_allowable(&self) -> bool {
        self.pending.rf.as_ref().is_some_and(|rf| rf.session_allowable)
    }
    /// Commits `outcome` unless another outcome won first; every caller gets
    /// the one outcome that was committed. A session answer records its
    /// allowance before the outcome wakes any waiter.
    ///
    /// The commit runs in its own task, spawned in the same poll as the
    /// claim, so dropping the caller (a disconnected answer handler) cannot
    /// leave the entry claimed without an outcome.
    ///
    /// `origin` names the approval whose session answer created the
    /// allowance that gives an `auto` outcome; it is recorded with it.
    async fn finish(self: &Arc<Self>, outcome: Outcome, origin: Option<String>) -> anyhow::Result<Outcome> {
        if self
            .claimed
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            let mut rx = self.outcome.subscribe();
            loop {
                let observed = *rx.borrow_and_update();
                if let Some(value) = observed {
                    return Ok(value);
                }
                rx.changed().await.context("approval waiter closed")?;
            }
        }
        // Owns one `Arc<Entry>`, the `Copy` outcome and the owned origin id;
        // no task-local state.
        let commit = tokio::spawn(CommitGuard(Arc::clone(self)).commit(outcome, origin));
        match commit.await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!("rf approval commit task ended without a result");
                // The guard has published `cancelled` already.
                Err(anyhow::anyhow!("approval commit task ended without a result"))
            }
        }
    }
}

/// The claimed entry of one commit. Whatever ends the commit, a panic or the
/// runtime dropping the task included, the entry ends with an outcome: on drop
/// it publishes `cancelled` unless an outcome was published.
struct CommitGuard(Arc<Entry>);
impl Drop for CommitGuard {
    fn drop(&mut self) {
        self.0.outcome.send_if_modified(|value| {
            if value.is_some() {
                return false;
            }
            *value = Some(Outcome::plain(Decision::Cancelled));
            true
        });
    }
}
impl CommitGuard {
    /// Writes the decision records of a claimed entry and publishes the
    /// outcome; on a failed write it publishes `cancelled`.
    async fn commit(self, outcome: Outcome, origin: Option<String>) -> anyhow::Result<Outcome> {
        let entry = &self.0;
        let result = async {
            let port = entry.port()?;
            if outcome.decision == Decision::Approved {
                port.review(
                    &entry.pending.subject().owner_id,
                    entry
                        .pending
                        .subject()
                        .session_key
                        .as_deref()
                        .context("approval session missing")?,
                    entry.pending.authority(),
                    true,
                )
                .await?;
            }
            port.record_rf_decision(
                &entry.pending,
                outcome.decision.as_str(),
                outcome.scope.map(Scope::as_str),
                outcome.auto.then_some(RfAuto::Session),
                origin.as_deref().filter(|_| outcome.auto),
            )
            .await?;
            Ok::<_, anyhow::Error>(outcome)
        }
        .await;
        match result {
            Ok(value) => {
                if value.scope == Some(Scope::Session) && entry.session_allowable() {
                    if let Some((scope, tool)) = allowance_of(&entry.pending) {
                        entry
                            .allowances
                            .grant(&scope, tool, &entry.pending.authority().call_id());
                    }
                }
                entry.outcome.send_replace(Some(value));
                Ok(value)
            }
            Err(error) => {
                entry.outcome.send_replace(Some(Outcome::plain(Decision::Cancelled)));
                // Fail closed and wake every waiter if the source cannot be committed.
                // The run can now reach its terminal, which closes the pending source transactionally.
                Err(error)
            }
        }
    }
}

pub(crate) struct RunApprovalResolver {
    pub(crate) scope: Value,
    pub(crate) streams: Arc<super::live_frames::StreamHub>,
    pub(crate) approvals: Arc<ApprovalHub>,
    /// Owned by the resolver and cancelled on drop; it must never be a token
    /// the run or job also holds (pass a child token of the run's token).
    pub(crate) cancellation: CancellationToken,
    pub(crate) wait_secs: u64,
    /// The run was woken by a session message and is its own root in the receiver session.
    pub(crate) woken: bool,
}
impl Drop for RunApprovalResolver {
    fn drop(&mut self) {
        self.cancellation.cancel();
        let root = self.scope.get("run_id").and_then(Value::as_str);
        self.approvals.entries.lock().retain(|_, entry| {
            if entry.cancel.is_cancelled()
                && entry
                    .pending
                    .rf
                    .as_ref()
                    .is_some_and(|rf| Some(rf.root_run_id.as_str()) == root)
            {
                entry.cancel.cancel();
                false
            } else {
                true
            }
        });
    }
}
#[async_trait::async_trait]
impl LiveTurn for RunApprovalResolver {
    fn frames(&self, envelope: &RuntimeEnvelope, tools: &HashSet<String>) -> Arc<dyn LiveFrameSink> {
        self.streams.producer(&self.scope, envelope, tools)
    }
    fn close_run(&self, run_id: &str) {
        // Cancelling an entry wakes its waiter task, which commits `cancelled`
        // exactly as a root cancel does. The durable pending row closes with
        // the run terminal.
        for entry in self.approvals.entries.lock().values() {
            if entry.pending.authority().run_id == run_id {
                entry.cancel.cancel();
            }
        }
    }
    async fn approve(&self, request: ToolApprovalRequest) -> ToolApprovalDecision {
        match self.resolve(request).await {
            Ok(decision) => decision,
            Err(error) => {
                tracing::warn!("rf approval ledger refused a call");
                ToolApprovalDecision::Denied {
                    cause: crate::tools::ApprovalDenialCause::LedgerRefused,
                    reason: format!(
                        "Approval policy refused this call (ledger_refused): {}. Do not retry this call",
                        crate::security::redaction::redacted_error_report(&error)
                    ),
                }
            }
        }
    }
}
impl RunApprovalResolver {
    async fn resolve(&self, request: ToolApprovalRequest) -> anyhow::Result<ToolApprovalDecision> {
        let ledger = request
            .context
            .approval_ledger
            .as_ref()
            .context("rf approval ledger unavailable")?;
        let keyring = crate::acl::approval_grant::WitnessKeyring::global()?;
        let port = ApprovalLedgerPort {
            memory: &ledger.memory,
            state_key: &ledger.state_key,
            workspace: &ledger.workspace,
            keyring,
        };
        let entry = ledger
            .catalog
            .entry_for_public_name(&request.descriptor.public_name)
            .context("approval capability unavailable")?;
        anyhow::ensure!(
            entry.root == request.descriptor.backend_name,
            "approval backend changed"
        );
        anyhow::ensure!((1..=86400).contains(&self.wait_secs), "invalid approval wait");
        // A call bound to one target always gets its own decision, as with the
        // terminal "always" answer.
        let session_allowable = !crate::security::approval_operation::requires_explicit_grant(
            &request.descriptor.public_name,
            &request.command.arguments,
        );
        let mut arguments = request.command.arguments.clone();
        crate::security::redaction::redact_json_value(&mut arguments);
        let preview = arguments
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or(serde_json::to_string(&arguments)?);
        let mut summary =
            crate::security::redaction::redact_secrets(&format!("{}: {}", request.descriptor.public_name, preview));
        let mut end = summary.len().min(512);
        while !summary.is_char_boundary(end) {
            end = end.saturating_sub(1);
        }
        summary.truncate(end);
        let text = |key| {
            self.scope
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .context("approval root scope missing")
        };
        let allowance = AllowanceScope {
            owner: request.context.envelope.resolved_owner_id(),
            session: text("session")?,
            agent: text("agent")?,
            incarnation: text("incarnation")?,
        };
        let auto = (session_allowable
            && self
                .approvals
                .allowances
                .allows(&allowance, &request.descriptor.public_name))
        .then_some(RfAuto::Session);
        // Provision the waiter before the source commit can wake the WS consumer.
        let registered = Mutex::new(None::<String>);
        let register_pending = |pending: &PendingCall| {
            let id = pending.authority().call_id();
            let mut entries = self.approvals.entries.lock();
            if let std::collections::hash_map::Entry::Vacant(slot) = entries.entry(id.clone()) {
                let (outcome, _) = watch::channel(None);
                slot.insert(Arc::new(Entry {
                    ledger: ledger.clone(),
                    pending: pending.clone(),
                    claimed: AtomicBool::new(false),
                    outcome,
                    cancel: self.cancellation.child_token(),
                    allowances: Arc::clone(&self.approvals.allowances),
                }));
                *registered.lock() = Some(id);
            }
        };
        let pending = port
            .record_pending_rf(
                &request.context.envelope,
                entry,
                &request.command.arguments,
                RfPending {
                    tool: request.descriptor.public_name.clone(),
                    summary,
                    root_session: allowance.session.clone(),
                    root_run_id: text("run_id")?,
                    agent: allowance.agent.clone(),
                    incarnation: allowance.incarnation.clone(),
                    wait_secs: self.wait_secs,
                    session_allowable,
                    auto,
                },
                &register_pending,
            )
            .await;
        let created = registered.into_inner();
        let pending = match pending {
            Ok(pending) => pending,
            Err(error) => {
                if let Some(id) = created {
                    self.approvals.entries.lock().remove(&id);
                }
                return Err(error);
            }
        };
        let id = pending.authority().call_id();
        let saved = ledger
            .memory
            .find_message_event_by_idempotency_key(&ledger.workspace, &format!("rf-decision:{id}"))
            .await?;
        let decision = if let Some(saved) = saved {
            if created.is_some() {
                self.approvals.entries.lock().remove(&id);
            }
            let value: Value =
                serde_json::from_str(saved.raw_payload_json.as_deref().context("approval decision missing")?)?;
            serde_json::from_value::<Decision>(value.get("decision").cloned().context("approval decision missing")?)?
        } else {
            let entry = self
                .approvals
                .entries
                .lock()
                .get(&id)
                .cloned()
                .context("approval waiter missing")?;
            // An allowance of this root session answers the call by itself,
            // through the same ledger records as an answer.
            let origin =
                allowance_of(&pending).and_then(|(scope, tool)| self.approvals.allowances.origin(&scope, tool));
            let allowed = entry.session_allowable()
                && (pending.rf.as_ref().is_some_and(|rf| rf.auto.is_some()) || origin.is_some());
            if allowed {
                let decided = entry.finish(Outcome::auto(), origin).await.unwrap_or_else(|_| {
                    tracing::warn!("rf approval allowance decision write failed");
                    Outcome::plain(Decision::Cancelled)
                });
                self.approvals.entries.lock().remove(&id);
                return self.conclude(&request, &port, &pending, decided.decision).await;
            }
            self.frames(&request.context.envelope, &HashSet::new())
                .awaiting_approval(&request.descriptor.public_name);
            if self.woken {
                tracing::info!(
                    wait_secs = self.wait_secs,
                    "message-woken turn is waiting for the owner's approval decision"
                );
            }
            let fresh = created.is_some();
            let mut rx = entry.outcome.subscribe();
            if fresh {
                let waiter = Arc::clone(&entry);
                tokio::spawn(async move {
                    let observed = *rx.borrow_and_update();
                    if observed.is_some() {
                        return;
                    }
                    let seconds = (waiter.pending.expires_at() - chrono::Utc::now())
                        .to_std()
                        .unwrap_or_default();
                    let selected = tokio::select! {
                        biased;
                        ()=waiter.cancel.cancelled()=>Some(Decision::Cancelled),
                        ()=tokio::time::sleep(seconds)=>Some(Decision::Expired),
                        _=rx.changed()=>None,
                    };
                    if let Some(decision) = selected {
                        if waiter.finish(Outcome::plain(decision), None).await.is_err() {
                            tracing::warn!("rf approval terminal write failed");
                        }
                    }
                });
            }
            let _pause = crate::agent::idle::pause_for_approval();
            let mut rx = entry.outcome.subscribe();
            let decided = loop {
                let observed = *rx.borrow_and_update();
                if let Some(value) = observed {
                    break value.decision;
                }
                rx.changed().await.context("approval wait closed")?;
            };
            self.approvals.entries.lock().remove(&id);
            decided
        };
        self.conclude(&request, &port, &pending, decision).await
    }

    /// The tool decision for a committed approval outcome; an approved call
    /// claims its one-shot grant.
    async fn conclude(
        &self,
        request: &ToolApprovalRequest,
        port: &ApprovalLedgerPort<'_>,
        pending: &PendingCall,
        decision: Decision,
    ) -> anyhow::Result<ToolApprovalDecision> {
        if decision == Decision::Cancelled {
            return Ok(ToolApprovalDecision::Cancelled {
                reason: "approval cancelled".to_owned(),
            });
        }
        if decision != Decision::Approved {
            return Ok(ToolApprovalDecision::Denied {
                cause: if decision == Decision::Expired {
                    crate::tools::ApprovalDenialCause::NoAnswer
                } else {
                    crate::tools::ApprovalDenialCause::UserRejected
                },
                reason: format!("approval {}", decision.as_str()),
            });
        }
        let grant = port
            .claim_if_approved(
                &request.context.envelope.resolved_owner_id(),
                &request.context.envelope.session_key,
                pending.authority(),
            )
            .await?
            .context("approved call grant unavailable")?;
        Ok(ToolApprovalDecision::Approved {
            runtime_approval_granted: true,
            runtime_grant: Some(serde_json::to_value(
                crate::security::policy::ApprovalGrant::from_verified_v2(
                    &request.descriptor.public_name,
                    "rf_run_approval",
                    grant,
                ),
            )?),
        })
    }
}

pub(crate) async fn decide(
    state: &super::AppState,
    owner: &str,
    session: &str,
    id: &str,
    body: Value,
) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse};
    let error = |status, code, message| super::api::capabilities::coded_error(status, code, message);
    let (decision, scope) = match parse_answer(&body) {
        Ok(answer) => answer,
        Err(message) => return error(StatusCode::BAD_REQUEST, "field_invalid", message),
    };
    let entry = state.rf_approvals.entries.lock().get(id).cloned();
    let Some(entry) = entry else {
        return recorded(state, owner, session, id, decision, scope).await;
    };
    let Some(rf) = entry.pending.rf.as_ref() else {
        return error(StatusCode::NOT_FOUND, "approval_unknown", "approval unknown");
    };
    if entry.pending.subject().owner_id != owner || rf.root_session != session {
        return error(StatusCode::CONFLICT, "approval_run_mismatch", "approval scope differs");
    }
    if scope == Some(Scope::Session) && !entry.session_allowable() {
        return error(
            StatusCode::BAD_REQUEST,
            "field_invalid",
            "scope session is not offered for this approval",
        );
    }
    let selected = if entry.cancel.is_cancelled() {
        Outcome::plain(Decision::Cancelled)
    } else if entry.pending.expires_at() <= chrono::Utc::now() {
        Outcome::plain(Decision::Expired)
    } else if decision == Decision::Approved {
        Outcome {
            scope: Some(scope.unwrap_or(Scope::Once)),
            ..Outcome::plain(decision)
        }
    } else {
        Outcome::plain(decision)
    };
    // The answer commits, and a session answer releases the other waiting
    // approvals, in a task of its own: a dropped handler cannot cut it short.
    // It owns the hub and the entry (`Arc`s); no task-local state.
    let hub = Arc::clone(&state.rf_approvals);
    let answered = Arc::clone(&entry);
    let committed = tokio::spawn(async move {
        let result = answered.finish(selected, None).await;
        if let Ok(actual) = &result {
            if actual.decision == decision && actual.scope == Some(Scope::Session) {
                release_waiting(&hub, &answered).await;
            }
        }
        result
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("approval answer task ended without a result")));
    match committed {
        Ok(actual) if actual.decision == Decision::Expired => {
            error(StatusCode::GONE, "approval_expired", "approval expired")
        }
        Ok(actual) if actual.decision == decision => {
            axum::Json(actual.answer(id, &entry.pending.authority().run_id)).into_response()
        }
        Ok(_) => error(StatusCode::CONFLICT, "approval_decided", "approval already decided"),
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_unavailable",
            "approval could not be committed",
        ),
    }
}
/// Parses `{"decision","scope"?}`. Every other key, an unknown value, and a
/// scope on a denial are refused, so a client field can never widen a decision.
fn parse_answer(body: &Value) -> Result<(Decision, Option<Scope>), &'static str> {
    let object = body.as_object().ok_or("body must be an object")?;
    if object.keys().any(|key| key != "decision" && key != "scope") {
        return Err("only decision and scope are accepted");
    }
    let decision = match object.get("decision").and_then(Value::as_str) {
        Some("approved") => Decision::Approved,
        Some("denied") => Decision::Denied,
        _ => return Err("decision must be approved or denied"),
    };
    let scope = match object.get("scope").map(Value::as_str) {
        None => None,
        Some(Some("once")) => Some(Scope::Once),
        Some(Some("session")) => Some(Scope::Session),
        Some(_) => return Err("scope must be once or session"),
    };
    if decision == Decision::Denied && scope.is_some() {
        return Err("scope applies only to an approved decision");
    }
    Ok((decision, scope))
}

/// After a session answer, approves the other approvals of the same tool in
/// the same root session that are still waiting. Each one keeps its single
/// outcome: one that an answer, expiry or cancellation decided first stays so.
async fn release_waiting(hub: &ApprovalHub, decided: &Arc<Entry>) {
    let Some((scope, tool)) = allowance_of(&decided.pending) else {
        return;
    };
    let now = chrono::Utc::now();
    let waiting: Vec<Arc<Entry>> = hub
        .entries
        .lock()
        .values()
        .filter(|entry| {
            !Arc::ptr_eq(entry, decided)
                && entry.session_allowable()
                && !entry.cancel.is_cancelled()
                && entry.pending.expires_at() > now
                && allowance_of(&entry.pending).is_some_and(|(other, name)| other == scope && name == tool)
        })
        .cloned()
        .collect();
    let origin = decided.pending.authority().call_id();
    for entry in waiting {
        if entry.finish(Outcome::auto(), Some(origin.clone())).await.is_err() {
            tracing::warn!("rf approval allowance decision write failed");
        }
    }
}

/// True when `id` names a durable pending call that carries no rf run scope.
///
/// A turn woken by a session-to-session message has no rf root, so its approval
/// is an ordinary call approval. The rf decide path cannot resolve it (it is
/// bound to an rf root session), the ordinary call approval path can. Any
/// lookup failure answers `false`, which keeps the rf path and its refusals.
pub(crate) async fn is_plain_call(state: &super::AppState, id: &str) -> bool {
    if state.rf_approvals.entries.lock().contains_key(id) {
        return false;
    }
    let Ok(authority) = RunCallAuthority::parse_call_id(id) else {
        return false;
    };
    let workspace = state.config.load_full().workspace_dir.to_string_lossy().into_owned();
    let Ok(Some(pending)) = state
        .mem
        .find_message_event_by_idempotency_key(&workspace, &authority.pending_key())
        .await
    else {
        return false;
    };
    let raw: Value = pending
        .raw_payload_json
        .as_deref()
        .and_then(|v| serde_json::from_str(v).ok())
        .unwrap_or_default();
    raw.get("record").is_some_and(Value::is_object) && raw.pointer("/record/rf").is_none_or(Value::is_null)
}
async fn recorded(
    state: &super::AppState,
    owner: &str,
    session: &str,
    id: &str,
    decision: Decision,
    scope: Option<Scope>,
) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse};
    let error = |status, code, message| super::api::capabilities::coded_error(status, code, message);
    let Ok(authority) = RunCallAuthority::parse_call_id(id) else {
        return error(StatusCode::NOT_FOUND, "approval_unknown", "approval unknown");
    };
    let workspace = state.config.load_full().workspace_dir.to_string_lossy().into_owned();
    let load = async {
        let pending = state
            .mem
            .find_message_event_by_idempotency_key(&workspace, &authority.pending_key())
            .await?;
        let resolved = state
            .mem
            .find_message_event_by_idempotency_key(&workspace, &format!("rf-decision:{}", authority.call_id()))
            .await?;
        Ok::<_, anyhow::Error>((pending, resolved))
    }
    .await;
    let (pending, resolved) = match load {
        Ok((Some(pending), resolved)) => (pending, resolved),
        Ok((None, _)) => return error(StatusCode::NOT_FOUND, "approval_unknown", "approval unknown"),
        Err(_) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "storage_unavailable",
                "approval lookup failed",
            );
        }
    };
    let raw: Value = pending
        .raw_payload_json
        .as_deref()
        .and_then(|v| serde_json::from_str(v).ok())
        .unwrap_or_default();
    if pending.owner_id.as_deref() != Some(owner)
        || raw.pointer("/record/rf/root_session").and_then(Value::as_str) != Some(session)
    {
        return error(StatusCode::CONFLICT, "approval_run_mismatch", "approval scope differs");
    }
    if scope == Some(Scope::Session)
        && raw.pointer("/record/rf/session_allowable").and_then(Value::as_bool) != Some(true)
    {
        return error(
            StatusCode::BAD_REQUEST,
            "field_invalid",
            "scope session is not offered for this approval",
        );
    }
    let value: Value = resolved
        .and_then(|e| e.raw_payload_json)
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default();
    match value.get("decision").and_then(Value::as_str) {
        Some("expired") => error(StatusCode::GONE, "approval_expired", "approval expired"),
        Some(actual) if actual == decision.as_str() => {
            // The first answer's scope stands; a repeat with another scope is the same decision.
            let mut answer = json!({"approval_id":id,"run_id":authority.run_id,"decision":actual});
            if let Some(object) = answer.as_object_mut() {
                for key in ["scope", "auto"] {
                    if let Some(field) = value.get(key).filter(|field| field.is_string()) {
                        object.insert(key.into(), field.clone());
                    }
                }
            }
            axum::Json(answer).into_response()
        }
        Some(_) => error(StatusCode::CONFLICT, "approval_decided", "approval already decided"),
        None => error(
            StatusCode::CONFLICT,
            "approval_run_mismatch",
            "approval run is no longer live",
        ),
    }
}
