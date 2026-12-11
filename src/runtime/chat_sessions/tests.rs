use super::*;
use crate::config::ScopeRule;
use crate::runtime::registry::{KillOutcome, WorkKind};

const SENDER: &str = "+15550001111";
const CHANNEL: &str = "wacli";
const LABEL: &str = "workstation";

/// Backdate a session's last pull, so the reporting boundary can be
/// exercised without waiting [`SILENT_AFTER`] out in real time. Test-only:
/// production has no way to move this clock, which is the point.
fn backdate_last_poll(session_id: &str, by: Duration) {
    if let Some(session) = SESSIONS.find(session_id) {
        let mut state = session.state.lock();
        state.last_poll = state.last_poll.and_then(|last| match last {
            LastPoll::Observed(at) => at.checked_sub(by).map(LastPoll::Observed),
            LastPoll::Restored(at) => Some(LastPoll::Restored(
                at.saturating_sub(u64::try_from(by.as_millis()).unwrap_or(u64::MAX)),
            )),
        });
    }
}

fn policy_with(rules: Vec<ScopeRule>, owners: &[&str]) -> SecurityPolicy {
    SecurityPolicy {
        scope_rules: rules,
        assign_owners: owners.iter().map(|entry| (*entry).to_string()).collect(),
        ..SecurityPolicy::default()
    }
}

fn correspondent() -> AssignPrincipal {
    AssignPrincipal::Correspondent {
        channel: CHANNEL.to_string(),
        sender: SENDER.to_string(),
        chat_type: "direct".to_string(),
    }
}

fn allow_all_rule() -> ScopeRule {
    ScopeRule {
        assign_allow: vec!["*".to_string()],
        ..ScopeRule::default()
    }
}

fn registered() -> Registration {
    register(LABEL, Some(4242)).expect("test: registration")
}

fn queue(policy: &SecurityPolicy, principal: &AssignPrincipal, session: &str, task: &str) -> AssignmentReceipt {
    assign(policy, principal, session, task, Disposition::Queue).expect("test: assignment accepted")
}

fn row_for(work_id: WorkId) -> Option<crate::runtime::registry::WorkSnapshot> {
    crate::runtime::registry::snapshot(work_id)
}

fn results_for(assignment_id: &str) -> Vec<(ResultStatus, String)> {
    results_after(0, RESULT_LOG_CAPACITY)
        .results
        .into_iter()
        .filter(|result| result.assignment_id == assignment_id)
        .map(|result| (result.status, result.summary))
        .collect()
}

// ── Authorization ───────────────────────────────────────────────────────

/// Default-deny, and a refusal that names nobody.
///
/// Both halves matter. The deny is the policy; the redaction is what stops
/// this from becoming the one place an identifier leaks in plaintext, which
/// is exactly the regression T23 had to clean up on the outbound side.
///
/// MUTATION GUARD: skip the `is_assignment_allowed` call in `assign` and the
/// deny assertion fails; interpolate the sender or the session id into
/// `ChatSessionError::NotAuthorized` and the redaction assertions fail.
#[tokio::test]
async fn an_unauthorized_correspondent_is_refused_and_the_refusal_names_nobody() {
    let session = registered();
    let policy = policy_with(vec![], &[]);

    let error = assign(
        &policy,
        &correspondent(),
        &session.session_id,
        "do a thing",
        Disposition::Queue,
    )
    .expect_err("test: assignment must be denied by default");

    let ChatSessionError::NotAuthorized { .. } = error else {
        panic!("test: expected a NotAuthorized refusal, got {error:?}");
    };
    let text = error.to_string();
    assert!(
        !text.contains(SENDER),
        "the refusal must not echo the plaintext sender: {text}"
    );
    assert!(
        !text.contains(&session.session_id),
        "the refusal must not echo the plaintext session id: {text}"
    );
    // The fingerprints it does carry are the shared ones, so this refusal,
    // the work-registry row and the session listing all speak of the same
    // parties in the same string.
    assert!(
        text.contains(&ref_for_channel_recipient(CHANNEL, SENDER)),
        "test: {text}"
    );
    assert!(text.contains(&session.session_ref), "test: {text}");
    assert!(
        text.contains(CHANNEL),
        "the channel is not sensitive and stays readable: {text}"
    );

    // Nothing reached the mailbox.
    let pulled = pull(&session.session_id, &session.token, &[], None).expect("test: pull");
    assert!(pulled.assignments.is_empty(), "expected an empty value");
    deregister(&session.session_id);
}

/// The owner path.
#[tokio::test]
async fn an_owner_may_fill_the_mailbox() {
    let session = registered();
    let policy = policy_with(vec![], &[&format!("{CHANNEL}:{SENDER}")]);

    let receipt = queue(&policy, &correspondent(), &session.session_id, "owner task");
    assert_eq!(receipt.queued_ahead, 0);

    let pulled = pull(&session.session_id, &session.token, &[], None).expect("test: pull");
    assert_eq!(pulled.assignments.len(), 1);
    assert_eq!(pulled.assignments.first().map(|a| a.task.as_str()), Some("owner task"));
    deregister(&session.session_id);
}

/// The scope-rule path, and that it really is the rule doing the work: the
/// same principal against a session the rule does not name is refused.
#[tokio::test]
async fn an_assign_allow_rule_may_fill_the_mailbox() {
    let named = registered();
    let other = register("laptop", None).expect("test: registration");
    let policy = policy_with(
        vec![ScopeRule {
            channel: Some(CHANNEL.to_string()),
            assign_allow: vec![format!("{LABEL}:*")],
            ..ScopeRule::default()
        }],
        &[],
    );

    queue(&policy, &correspondent(), &named.session_id, "granted");
    let refused = assign(
        &policy,
        &correspondent(),
        &other.session_id,
        "not granted",
        Disposition::Queue,
    )
    .expect_err("test: a session the rule does not name stays denied");
    assert!(matches!(refused, ChatSessionError::NotAuthorized { .. }));

    assert_eq!(
        pull(&named.session_id, &named.token, &[], None)
            .expect("test: pull")
            .assignments
            .len(),
        1
    );
    assert!(
        pull(&other.session_id, &other.token, &[], None)
            .expect("test: pull")
            .assignments
            .is_empty(),
        "expected an empty value"
    );
    deregister(&named.session_id);
    deregister(&other.session_id);
}

/// The operator plane is authorized by construction: it satisfied the
/// gateway's bearer check, and this runtime deliberately mints no second
/// credential for it.
#[tokio::test]
async fn the_operator_plane_needs_no_rule() {
    let session = registered();
    let policy = policy_with(vec![], &[]);
    queue(
        &policy,
        &AssignPrincipal::operator_plane(),
        &session.session_id,
        "operator task",
    );
    assert_eq!(
        pull(&session.session_id, &session.token, &[], None)
            .expect("test: pull")
            .assignments
            .len(),
        1
    );
    deregister(&session.session_id);
}

/// An unauthorized principal must not be able to use this call to learn
/// which sessions exist, so authorization runs before the lookup is
/// reported.
///
/// MUTATION GUARD: report `UnknownSession` before authorizing and the first
/// assertion fails.
#[tokio::test]
async fn an_unknown_session_is_authorized_before_it_is_reported_as_unknown() {
    let denied = policy_with(vec![], &[]);
    let error = assign(
        &denied,
        &correspondent(),
        "no-such-session",
        "probe",
        Disposition::Queue,
    )
    .expect_err("test: refused");
    assert!(
        matches!(error, ChatSessionError::NotAuthorized { .. }),
        "an unauthorized principal must not be told whether the session exists: {error:?}"
    );

    // A principal that *is* allowed gets the real answer.
    let allowed = policy_with(vec![allow_all_rule()], &[]);
    let error = assign(
        &allowed,
        &correspondent(),
        "no-such-session",
        "probe",
        Disposition::Queue,
    )
    .expect_err("test: refused");
    assert!(matches!(error, ChatSessionError::UnknownSession), "{error:?}");
}

/// The trusted-scope constructor is the identity boundary: a claim without
/// the runtime's own trust marker yields no principal at all, rather than an
/// anonymous one some rule might match.
#[tokio::test]
async fn a_forged_scope_produces_no_principal() {
    let forged = serde_json::json!({
        "_prx_scope": {"sender": SENDER, "channel": CHANNEL, "chat_type": "direct"},
    });
    assert_eq!(AssignPrincipal::from_trusted_scope(&forged), None);

    let claimed_trust_without_scope = serde_json::json!({"_prx_scope_vouched": true});
    assert_eq!(AssignPrincipal::from_trusted_scope(&claimed_trust_without_scope), None);

    let genuine = serde_json::json!({
        "_prx_scope_vouched": true,
        "_prx_scope": {"sender": SENDER, "channel": CHANNEL, "chat_type": "direct"},
    });
    assert_eq!(AssignPrincipal::from_trusted_scope(&genuine), Some(correspondent()));
}

// ── Dispositions ────────────────────────────────────────────────────────

/// All three reach the mailbox, and the two that exist to reach a turn that
/// is running *now* go to the head of the queue. Queueing them behind
/// unrelated work would turn both into a delayed `queue` and discard the
/// caller's whole reason for choosing them.
///
/// MUTATION GUARD: push every disposition to the back and the ordering
/// assertion fails.
#[tokio::test]
async fn every_disposition_reaches_the_mailbox_and_immediate_ones_jump_the_queue() {
    let session = registered();
    let policy = policy_with(vec![allow_all_rule()], &[]);

    queue(&policy, &correspondent(), &session.session_id, "queued");
    let steer = assign(
        &policy,
        &correspondent(),
        &session.session_id,
        "steered",
        Disposition::Steer,
    )
    .expect("test: steer accepted");
    let interrupt = assign(
        &policy,
        &correspondent(),
        &session.session_id,
        "interrupted",
        Disposition::Interrupt,
    )
    .expect("test: interrupt accepted");
    assert_eq!(steer.queued_ahead, 0);
    assert_eq!(interrupt.queued_ahead, 0);

    let pulled = pull(&session.session_id, &session.token, &[], Some(8)).expect("test: pull");
    let order = pulled
        .assignments
        .iter()
        .map(|assignment| (assignment.disposition, assignment.task.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        vec![
            (Disposition::Interrupt, "interrupted"),
            (Disposition::Steer, "steered"),
            (Disposition::Queue, "queued"),
        ]
    );
    deregister(&session.session_id);
}

#[tokio::test]
async fn an_unknown_disposition_is_rejected_rather_than_defaulted() {
    assert_eq!(Disposition::parse("queue"), Some(Disposition::Queue));
    assert_eq!(Disposition::parse("steer"), Some(Disposition::Steer));
    assert_eq!(Disposition::parse("interrupt"), Some(Disposition::Interrupt));
    assert_eq!(Disposition::parse("kill"), None);
    assert_eq!(Disposition::parse(""), None);
}

// ── Delivery guarantee ──────────────────────────────────────────────────

/// A pull that the caller never acknowledged is redelivered, not lost.
///
/// This is the whole ack contract: the response may be dropped in flight or
/// the puller may die between receiving and handling it, and neither may
/// consume the work. Reclaiming on the *next pull* is what replaces the
/// visibility timeout a queue would normally use — evidence, not a clock.
///
/// MUTATION GUARD: retire an assignment when it is handed out instead of
/// when it is acknowledged, and the redelivery assertion fails.
#[tokio::test]
async fn an_unacknowledged_pull_is_redelivered_rather_than_lost() {
    let session = registered();
    let policy = policy_with(vec![allow_all_rule()], &[]);
    let receipt = queue(&policy, &correspondent(), &session.session_id, "must survive");

    let first = pull(&session.session_id, &session.token, &[], None).expect("test: first pull");
    assert_eq!(first.assignments.len(), 1);
    assert_eq!(first.assignments.first().map(|a| a.deliveries), Some(1));
    assert_eq!(first.requeued, 0);

    // The caller vanished without acknowledging. The next pull hands the
    // same assignment back, flagged as a redelivery.
    let second = pull(&session.session_id, &session.token, &[], None).expect("test: second pull");
    assert_eq!(second.requeued, 1);
    assert_eq!(second.assignments.len(), 1);
    assert_eq!(
        second.assignments.first().map(|a| a.assignment_id.as_str()),
        Some(receipt.assignment_id.as_str())
    );
    assert_eq!(
        second.assignments.first().map(|a| a.deliveries),
        Some(2),
        "a redelivery must announce itself so the puller can dedupe on the assignment id"
    );

    // Once acknowledged it stops coming back, and it is still outstanding
    // rather than forgotten — the session owes a result for it.
    let third = pull(
        &session.session_id,
        &session.token,
        std::slice::from_ref(&receipt.assignment_id),
        None,
    )
    .expect("test: third pull");
    assert_eq!(third.acked, 1);
    assert_eq!(third.requeued, 0);
    assert!(third.assignments.is_empty(), "expected an empty value");

    let fourth = pull(&session.session_id, &session.token, &[], None).expect("test: fourth pull");
    assert!(
        fourth.assignments.is_empty(),
        "an acknowledged assignment must not be redelivered"
    );
    assert!(row_for(receipt.work_id).is_some(), "it is still outstanding work");
    deregister(&session.session_id);
}

/// A batch bigger than the ceiling is not lost: the remainder stays at the
/// head of the queue and `queued_remaining` says so.
#[tokio::test]
async fn a_pull_hands_over_at_most_the_requested_batch() {
    let session = registered();
    let policy = policy_with(vec![allow_all_rule()], &[]);
    for index in 0..3 {
        queue(&policy, &correspondent(), &session.session_id, &format!("task {index}"));
    }

    let first = pull(&session.session_id, &session.token, &[], Some(2)).expect("test: pull");
    assert_eq!(first.assignments.len(), 2);
    assert_eq!(first.queued_remaining, 1);
    assert_eq!(first.assignments.first().map(|a| a.task.as_str()), Some("task 0"));
    deregister(&session.session_id);
}

#[tokio::test]
async fn a_wrong_session_token_cannot_drain_the_mailbox() {
    let session = registered();
    let policy = policy_with(vec![allow_all_rule()], &[]);
    queue(&policy, &correspondent(), &session.session_id, "private work");

    assert_eq!(
        pull(&session.session_id, "not-the-token", &[], None).expect_err("test: refused"),
        ChatSessionError::BadToken
    );
    assert_eq!(
        pull(&session.session_id, "", &[], None).expect_err("test: refused"),
        ChatSessionError::BadToken
    );
    // The rightful holder still gets it.
    assert_eq!(
        pull(&session.session_id, &session.token, &[], None)
            .expect("test: pull")
            .assignments
            .len(),
        1
    );
    deregister(&session.session_id);
}

// ── Visibility and the kill path ────────────────────────────────────────

/// A queued assignment is listed in the work registry the whole time it
/// waits, and killing that row really removes it from the mailbox.
///
/// Once nothing expires on its own, being *seen* is the precondition for
/// being ended — and a row that can be retired while the work stays queued
/// would be a visible lie rather than an invisible hang.
///
/// MUTATION GUARD: drop the `register_sub_agent` call and the listing
/// assertion fails; drop `watch_for_kill` and the kill is reported as
/// merely requested while the assignment is still delivered.
#[tokio::test]
async fn a_queued_assignment_is_listed_and_a_kill_discards_it() {
    let session = registered();
    let policy = policy_with(vec![allow_all_rule()], &[]);
    let receipt = queue(&policy, &correspondent(), &session.session_id, "kill me");

    let row = row_for(receipt.work_id).expect("test: the assignment must be listed while it waits");
    assert_eq!(row.kind, WorkKind::SubAgent);
    assert_eq!(
        row.parent, None,
        "an assignment outlives the turn that requested it, so it is a lineage root"
    );
    assert_eq!(
        row.run_id.as_deref(),
        Some(receipt.assignment_id.as_str()),
        "its run id is its own assignment id, never one borrowed from the requester"
    );

    let outcomes = crate::runtime::registry::kill(receipt.work_id, true).await;
    assert_eq!(
        outcomes.first().map(|result| result.outcome),
        Some(KillOutcome::Killed),
        "the kill must be confirmed by the row leaving the registry, not merely issued"
    );

    assert!(row_for(receipt.work_id).is_none());
    assert!(
        pull(&session.session_id, &session.token, &[], None)
            .expect("test: pull")
            .assignments
            .is_empty(),
        "a killed assignment must not still be delivered"
    );
    assert_eq!(
        results_for(&receipt.assignment_id),
        vec![(
            ResultStatus::Cancelled,
            "the assignment's work item was killed by an operator".to_string()
        )],
        "whoever asked for the work must be able to learn it will not arrive"
    );
    deregister(&session.session_id);
}

/// The row names the channel in the clear and both parties only as the
/// shared fingerprint, and never carries the task body.
///
/// MUTATION GUARD: interpolate the session id, the sender or the task into
/// the work name and this test fails.
#[tokio::test]
async fn an_assignment_row_names_the_channel_but_fingerprints_the_parties() {
    let session = registered();
    let policy = policy_with(vec![allow_all_rule()], &[]);
    let receipt = assign(
        &policy,
        &correspondent(),
        &session.session_id,
        "a secret instruction",
        Disposition::Interrupt,
    )
    .expect("test: assignment accepted");

    let row = row_for(receipt.work_id).expect("test: listed");
    let name = row.name.to_string();
    assert!(!name.contains(SENDER), "plaintext sender in a registry row: {name}");
    assert!(
        !name.contains(&session.session_id),
        "plaintext session id in a registry row: {name}"
    );
    assert!(
        !name.contains("a secret instruction"),
        "the task body must never enter the registry: {name}"
    );
    assert!(
        name.contains(&ref_for_channel_recipient(CHANNEL, SENDER)),
        "test: {name}"
    );
    assert!(name.contains(&session.session_ref), "test: {name}");
    assert!(name.contains(CHANNEL), "the channel stays readable: {name}");
    assert!(name.contains("interrupt"), "the disposition stays readable: {name}");

    deregister(&session.session_id);
}

/// An operator-plane assignment has no identity to protect, so its row says
/// so plainly rather than fingerprinting a constant.
#[tokio::test]
async fn an_operator_plane_row_names_the_plane_itself() {
    let session = registered();
    let policy = policy_with(vec![], &[]);
    let receipt = queue(&policy, &AssignPrincipal::operator_plane(), &session.session_id, "task");
    let row = row_for(receipt.work_id).expect("test: listed");
    assert!(
        row.name.contains(&format!("from {OPERATOR_PLANE_CHANNEL}")),
        "{}",
        row.name
    );
    deregister(&session.session_id);
}

// ── Results ─────────────────────────────────────────────────────────────

/// Reporting a result retires the registry row and puts the outcome on the
/// feed, with the origin still recoverable in-process so it can be answered.
#[tokio::test]
async fn a_result_retires_the_row_and_reaches_the_feed() {
    let session = registered();
    let policy = policy_with(vec![allow_all_rule()], &[]);
    let receipt = queue(&policy, &correspondent(), &session.session_id, "report me");
    pull(&session.session_id, &session.token, &[], None).expect("test: pull");

    let seq = report(
        &session.session_id,
        &session.token,
        &receipt.assignment_id,
        ResultStatus::Completed,
        "done",
    )
    .expect("test: result accepted");
    assert!(seq > 0);
    assert!(
        row_for(receipt.work_id).is_none(),
        "a finished assignment retires its row"
    );

    let entry = results_after(seq - 1, 1)
        .results
        .into_iter()
        .find(|result| result.assignment_id == receipt.assignment_id)
        .expect("test: the result must reach the feed");
    assert_eq!(entry.status, ResultStatus::Completed);
    assert_eq!(entry.summary, "done");
    assert_eq!(entry.session_label, LABEL);
    assert_eq!(
        entry.origin,
        correspondent(),
        "the in-process feed keeps the origin so the answer can be routed back"
    );

    // Reporting twice is a *replay*, not a second completion: a chat whose
    // report lost its response retries it, and the recorded sequence is
    // what answers the retry.
    assert_eq!(
        report(
            &session.session_id,
            &session.token,
            &receipt.assignment_id,
            ResultStatus::Completed,
            "again",
        )
        .expect("test: a replayed report is answered, not refused"),
        seq,
        "a replay may not mint a second completion sequence"
    );
    assert_eq!(
        results_for(&receipt.assignment_id).len(),
        1,
        "and it may not duplicate the record either"
    );
    deregister(&session.session_id);
}

/// `cancelled` is this runtime's own verdict about work it ended, so a
/// session cannot claim it and make an operator kill look like a client
/// giving up.
#[tokio::test]
async fn a_session_cannot_report_a_cancellation() {
    assert_eq!(ResultStatus::parse("completed"), Some(ResultStatus::Completed));
    assert_eq!(ResultStatus::parse("failed"), Some(ResultStatus::Failed));
    assert_eq!(ResultStatus::parse("rejected"), Some(ResultStatus::Rejected));
    assert_eq!(ResultStatus::parse("cancelled"), None);
}

/// Deregistering does not silently swallow outstanding work.
#[tokio::test]
async fn deregistering_cancels_outstanding_work_visibly() {
    let session = registered();
    let policy = policy_with(vec![allow_all_rule()], &[]);
    let receipt = queue(&policy, &correspondent(), &session.session_id, "orphaned");

    assert_eq!(deregister(&session.session_id), Some(1));
    assert!(row_for(receipt.work_id).is_none());
    assert_eq!(
        results_for(&receipt.assignment_id)
            .into_iter()
            .map(|(status, _)| status)
            .collect::<Vec<_>>(),
        vec![ResultStatus::Cancelled]
    );
    assert_eq!(deregister(&session.session_id), None);
}

// ── Liveness reporting ──────────────────────────────────────────────────

#[tokio::test]
async fn liveness_is_classified_from_the_last_pull() {
    assert_eq!(liveness_for(None), ChatLiveness::NeverPolled);
    assert_eq!(liveness_for(Some(Duration::from_secs(1))), ChatLiveness::Polling);
    assert_eq!(liveness_for(Some(SILENT_AFTER)), ChatLiveness::Polling);
    assert_eq!(
        liveness_for(Some(SILENT_AFTER + Duration::from_secs(1))),
        ChatLiveness::Silent
    );
}

/// A session that has gone quiet is *reported* as quiet and left entirely
/// alone: still registered, still holding its queue, still able to come
/// back. Evicting it would discard queued work on a guess about duration,
/// which is exactly the wall-clock mistake this runtime does not make.
///
/// MUTATION GUARD: evict a silent session anywhere in `list` and the
/// "still listed" or "its queue survived" assertion fails.
#[tokio::test]
async fn a_silent_session_is_reported_and_never_evicted() {
    let session = registered();
    let policy = policy_with(vec![allow_all_rule()], &[]);
    queue(
        &policy,
        &correspondent(),
        &session.session_id,
        "waiting for a quiet chat",
    );

    let listed = |id: &str| {
        list()
            .into_iter()
            .find(|view| view.session_id == id)
            .expect("test: the session must stay listed")
    };
    assert_eq!(listed(&session.session_id).liveness, ChatLiveness::NeverPolled);
    assert_eq!(listed(&session.session_id).queued, 1);

    // One pull, then a long silence.
    pull(&session.session_id, &session.token, &[], Some(1)).expect("test: pull");
    assert_eq!(listed(&session.session_id).liveness, ChatLiveness::Polling);
    backdate_last_poll(&session.session_id, SILENT_AFTER + Duration::from_mins(1));

    let view = listed(&session.session_id);
    assert_eq!(view.liveness, ChatLiveness::Silent);
    assert!(
        view.last_poll_age_secs.is_some_and(|age| age > SILENT_AFTER.as_secs()),
        "the raw age is reported too, so an operator can draw their own line: {:?}",
        view.last_poll_age_secs
    );
    assert_eq!(view.delivered, 1, "its outstanding work is untouched");

    // And it can simply come back.
    pull(&session.session_id, &session.token, &[], None).expect("test: pull");
    assert_eq!(listed(&session.session_id).liveness, ChatLiveness::Polling);
    deregister(&session.session_id);
}

// ── Boundaries ──────────────────────────────────────────────────────────

#[tokio::test]
async fn empty_and_oversized_fields_are_refused_at_the_boundary() {
    assert!(matches!(register("  ", None), Err(ChatSessionError::Invalid(_))));
    assert!(matches!(
        register(&"x".repeat(MAX_LABEL_LEN + 1), None),
        Err(ChatSessionError::Invalid(_))
    ));

    let session = registered();
    let policy = policy_with(vec![allow_all_rule()], &[]);
    assert!(matches!(
        assign(
            &policy,
            &correspondent(),
            &session.session_id,
            "   ",
            Disposition::Queue
        ),
        Err(ChatSessionError::Invalid(_))
    ));
    assert!(matches!(
        assign(
            &policy,
            &correspondent(),
            &session.session_id,
            &"x".repeat(MAX_TASK_LEN + 1),
            Disposition::Queue,
        ),
        Err(ChatSessionError::Invalid(_))
    ));
    deregister(&session.session_id);
}

// ── Persistence ─────────────────────────────────────────────────────────
//
// "Restart the daemon" is expressed here as *a second `ChatSessions`
// instance opened on the same database file*, which is exactly what the
// gateway does on the way up. These tests deliberately never touch the
// process-wide `SESSIONS`: a global that every other test in this file
// shares could not be restarted without destroying them, and a persistence
// test that had to serialize against the whole module would be the first
// thing to be quietly disabled.

/// Open a fresh registry over `path` and replay whatever is there.
fn mailbox_at(path: &std::path::Path) -> Arc<ChatSessions> {
    let store = SqliteMailboxStore::open(path).expect("test: open the mailbox store");
    let sessions = Arc::new(ChatSessions::new());
    sessions.attach_store(Arc::new(store));
    sessions
}

fn operator_policy() -> SecurityPolicy {
    policy_with(vec![], &[])
}

/// Everything a session would be handed on its next pull, as task strings.
fn tasks_in_order(pulled: &Pulled) -> Vec<String> {
    pulled
        .assignments
        .iter()
        .map(|assignment| assignment.task.clone())
        .collect()
}

/// The whole durability claim in one flow: a restart keeps the queue, keeps
/// its order, keeps the credential, and keeps the accounting.
///
/// MUTATION GUARD: drop the "delivered goes back to the head" arm of
/// `hydrate` and the order assertion fails; drop the `enqueue`
/// write-through in `assign` and the count assertion fails (nothing is
/// stored to replay); store the token instead of its hash and
/// `the_mailbox_file_never_holds_a_plaintext_token` fails.
#[tokio::test]
async fn a_restart_replays_the_mailbox_and_the_old_token_still_pulls() {
    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");
    let policy = operator_policy();
    let principal = AssignPrincipal::operator_plane();

    let registration = {
        let before = mailbox_at(&db);
        let registration = before.register(LABEL, Some(4242)).expect("test: registration");
        for task in ["first", "second", "third"] {
            before
                .assign(&policy, &principal, &registration.session_id, task, Disposition::Queue)
                .expect("test: assignment accepted");
        }
        // One handed out and deliberately left unacknowledged: it is the
        // assignment whose position after the restart is the whole point.
        let pulled = before
            .pull(&registration.session_id, &registration.token, &[], Some(1))
            .expect("test: pull");
        assert_eq!(tasks_in_order(&pulled), vec!["first".to_string()]);
        registration
    };

    // ── Restart ──
    let after = mailbox_at(&db);
    let pulled = after
        .pull(&registration.session_id, &registration.token, &[], None)
        .expect("test: the session id and token minted before the restart must still pull");
    assert_eq!(
        tasks_in_order(&pulled),
        vec!["first".to_string(), "second".to_string(), "third".to_string()],
        "nothing may be lost, and the unacknowledged delivery must come back at the head"
    );
    assert_eq!(
        pulled.assignments.first().map(|assignment| assignment.deliveries),
        Some(2),
        "the redelivered assignment must say it is a repeat, so its id can be used as an idempotency key"
    );

    // A wrong token is still a wrong token after a restart: the stored hash
    // is the same comparison the live registry made.
    assert_eq!(
        after
            .pull(&registration.session_id, "not-the-token", &[], None)
            .expect_err("test: refused"),
        ChatSessionError::BadToken
    );

    // ── Acknowledge one, restart again ──
    let acked = pulled
        .assignments
        .first()
        .map(|assignment| assignment.assignment_id.clone())
        .expect("test: an assignment to acknowledge");
    after
        .pull(
            &registration.session_id,
            &registration.token,
            std::slice::from_ref(&acked),
            Some(0),
        )
        .expect("test: acknowledging pull");

    let after_ack = mailbox_at(&db);
    let pulled = after_ack
        .pull(&registration.session_id, &registration.token, &[], None)
        .expect("test: pull");
    assert_eq!(
        tasks_in_order(&pulled),
        vec!["second".to_string(), "third".to_string()],
        "work the session acknowledged is work it still holds; redelivering it would be this runtime \
             deciding a live chat had lost it"
    );
    assert!(
        after_ack
            .list()
            .iter()
            .any(|session| session.session_id == registration.session_id && session.accepted == 1),
        "the acknowledged assignment must be restored as accepted, not silently dropped"
    );

    // ── Deregister, restart again ──
    after_ack.deregister(&registration.session_id);
    let after_exit = mailbox_at(&db);
    assert_eq!(
        after_exit
            .pull(&registration.session_id, &registration.token, &[], None)
            .expect_err("test: a withdrawn session must not come back"),
        ChatSessionError::UnknownSession
    );
    assert!(after_exit.list().is_empty(), "the session row itself must be gone");
}

/// The token is a secret that exists in the clear for exactly one response.
///
/// Asserted against the file rather than against the code, because the way
/// this regresses is a well-meant "store the token so a chat can recover
/// it" — which the wording of `Registration` already forbids.
#[tokio::test]
async fn the_mailbox_file_never_holds_a_plaintext_token() {
    let dir = tempfile::tempdir().expect("test: tempdir");
    let db = dir.path().join("state").join("chat-mailbox.db");
    let sessions = mailbox_at(&db);
    let registration = sessions.register(LABEL, None).expect("test: registration");
    sessions
        .assign(
            &operator_policy(),
            &AssignPrincipal::operator_plane(),
            &registration.session_id,
            "do a thing",
            Disposition::Queue,
        )
        .expect("test: assignment accepted");

    let conn = rusqlite::Connection::open(&db).expect("test: open the mailbox file");
    let pattern = format!("%{}%", registration.token);
    let hits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM chat_sessions
                 WHERE session_id LIKE ?1 OR label LIKE ?1 OR token_hash LIKE ?1",
            rusqlite::params![pattern],
            |row| row.get(0),
        )
        .expect("test: query the session rows");
    assert_eq!(hits, 0, "the mailbox database must never hold the token in the clear");

    // And the hash that *is* there is the one the live registry compares
    // against, so the check is not merely "some other string".
    let stored: String = conn
        .query_row(
            "SELECT token_hash FROM chat_sessions WHERE session_id = ?1",
            rusqlite::params![registration.session_id],
            |row| row.get(0),
        )
        .expect("test: read the stored hash");
    assert_eq!(stored, hash_token(&registration.token));

    // Belt and braces: the raw bytes do not contain it either, so a token
    // cannot hide in a table this query forgot to name. Scanned over the
    // `-wal` and `-shm` sidecars as well as the database file: under WAL
    // everything written since the last checkpoint is in the sidecar, so a
    // scan of the main file alone would pass over a 4 KiB header while the
    // data sat next to it.
    drop(conn);
    let mut scanned = 0usize;
    for file in mailbox_files(&db) {
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        scanned += 1;
        assert!(
            !bytes
                .windows(registration.token.len())
                .any(|window| window == registration.token.as_bytes()),
            "the token must not appear anywhere in {}",
            file.display()
        );
    }
    assert!(
        scanned >= 2,
        "the scan is only meaningful if it saw the sidecars: {scanned} file(s) read"
    );
}

/// Every file the mailbox database consists of, sidecars included.
fn mailbox_files(db: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = vec![db.to_path_buf()];
    for suffix in ["-wal", "-shm"] {
        let mut name = db.as_os_str().to_os_string();
        name.push(suffix);
        files.push(std::path::PathBuf::from(name));
    }
    files
}

// ── Ordering, idempotence and atomicity ─────────────────────────────────

mod mailbox_privacy;

mod report_budget;
