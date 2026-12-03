//! Resume after a session save that did not land.
//!
//! The ordered commit of a chat turn writes the turn's `message.created` rows
//! and its `turn.finalized` marker before the session record is saved. When
//! that save fails or times out the chat stops, and the record misses turns the
//! event log holds as answered. On load the record is reconciled with the
//! replay window the resume already reads: every answered turn after the
//! record's newest known event is appended, with its event ids, in the log's
//! order.
//!
//! The log is the source of which turns were answered; the record stays the
//! source of everything derived (handoffs, compaction state, tool evidence,
//! usage). Nothing is saved here: the reconciled session is the reducer's start
//! state and its first save persists it, so a load quit before any save
//! reconciles the same way again (the anchor moves only when a save lands).

use super::session::ChatTurn;
use crate::memory::MessageEvent;
use crate::memory::branch_copy::CONTEXT_SWITCH_EVENT_TYPE;
use std::collections::HashMap;

const CHAT_SOURCE: &str = "chat";
const MESSAGE_CREATED: &str = "message.created";
const TURN_FINALIZED: &str = "turn.finalized";
const COMPLETED: &str = "completed";

/// The turns to append to a loaded record and what was left out.
#[derive(Debug, Default)]
pub(super) struct Reconciliation {
    /// The turns to append, in log order, each with its event id.
    pub(super) turns: Vec<ChatTurn>,
    /// Answered turns recovered (a pair, or a reply to the record's last
    /// request, counts once).
    pub(super) recovered: usize,
    /// Runs after the anchor without a completed finalization or a reply row
    /// (cancelled, failed or still open): never appended.
    pub(super) skipped_unanswered: usize,
    /// Runs after the anchor whose rows do not form one request and one reply
    /// (two user or two assistant rows, a reply before its request, a marker
    /// naming another reply, a message row without a run): never appended.
    pub(super) skipped_ambiguous: usize,
}

/// The rows of one run after the anchor.
#[derive(Default)]
struct RunRows<'e> {
    /// Id of the run's first row after the anchor: the run's place in the log.
    first_id: i64,
    users: Vec<&'e MessageEvent>,
    assistants: Vec<&'e MessageEvent>,
    finalized: Vec<&'e MessageEvent>,
}

/// The answered turns of `events` (the session's replay window, ascending by
/// id) that `record` (the loaded record's turns) does not hold. Empty when the
/// record cannot be reconciled; the reason is logged.
pub(super) fn reconcile(record: &[ChatTurn], events: &[MessageEvent]) -> Reconciliation {
    // 1. The anchor: the newest record turn whose row is known.
    let Some((anchor_index, anchor_event_id)) = record
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, turn)| turn.event_id.as_deref().map(|event_id| (index, event_id)))
    else {
        tracing::debug!("session record has no known event; not reconciled with its event log");
        return Reconciliation::default();
    };
    // A record turn after the anchor has no known row: appending from the log
    // could hold that turn twice.
    let unknown_after_anchor = record
        .get(anchor_index.saturating_add(1)..)
        .unwrap_or_default()
        .iter()
        .filter(|turn| !turn.context_handoff && matches!(turn.role.as_str(), "user" | "assistant"))
        .count();
    if unknown_after_anchor > 0 {
        tracing::warn!(
            unknown_after_anchor,
            "session record holds turns after its newest known event; not reconciled"
        );
        return Reconciliation::default();
    }
    // 2. The anchor's row in the window.
    let Some(anchor_position) = events.iter().position(|event| event.event_id == anchor_event_id) else {
        tracing::warn!("session record may be behind its event log beyond the replay window; not reconciled");
        return Reconciliation::default();
    };
    let Some(anchor_row) = events.get(anchor_position) else {
        return Reconciliation::default();
    };
    let after = events.get(anchor_position.saturating_add(1)..).unwrap_or_default();
    // 3. A switch the record never adopted: its turns may have been folded.
    if after.iter().any(|event| event.event_type == CONTEXT_SWITCH_EVENT_TYPE) {
        tracing::warn!("session record is behind a context switch it never adopted; not reconciled");
        return Reconciliation::default();
    }
    // 4. The rows after the anchor, by run, in log order.
    let mut reconciliation = Reconciliation::default();
    let mut runs: HashMap<&str, RunRows<'_>> = HashMap::new();
    for event in after.iter().filter(|event| event.source.as_str() == CHAT_SOURCE) {
        let is_message = event.event_type == MESSAGE_CREATED && matches!(event.role.as_str(), "user" | "assistant");
        let is_marker = event.event_type == TURN_FINALIZED;
        if !is_message && !is_marker {
            continue;
        }
        let Some(run_id) = event.run_id.as_deref() else {
            if is_message {
                reconciliation.skipped_ambiguous = reconciliation.skipped_ambiguous.saturating_add(1);
            }
            continue;
        };
        let rows = runs.entry(run_id).or_insert_with(|| RunRows {
            first_id: event.id,
            ..RunRows::default()
        });
        match (is_marker, event.role.as_str()) {
            (true, _) => rows.finalized.push(event),
            (false, "user") => rows.users.push(event),
            (false, _) => rows.assistants.push(event),
        }
    }
    // The record's last request, when the anchor is that request: its reply
    // alone may be missing.
    let anchor_request_run = (anchor_row.event_type == MESSAGE_CREATED
        && anchor_row.role == "user"
        && record.get(anchor_index).is_some_and(|turn| turn.role == "user"))
    .then_some(anchor_row.run_id.as_deref())
    .flatten();
    let mut ordered = runs.into_iter().collect::<Vec<_>>();
    ordered.sort_by_key(|(_, rows)| rows.first_id);
    for (run_id, rows) in ordered {
        let reply_only = anchor_request_run == Some(run_id);
        let request = if reply_only {
            if !rows.users.is_empty() {
                reconciliation.skipped_ambiguous = reconciliation.skipped_ambiguous.saturating_add(1);
                continue;
            }
            anchor_row
        } else {
            match rows.users.as_slice() {
                [request] => *request,
                // The anchor's own run (a reply already in the record) or
                // rows of another kind only: nothing to recover.
                [] => continue,
                _ => {
                    reconciliation.skipped_ambiguous = reconciliation.skipped_ambiguous.saturating_add(1);
                    continue;
                }
            }
        };
        let reply = match rows.assistants.as_slice() {
            [] => {
                reconciliation.skipped_unanswered = reconciliation.skipped_unanswered.saturating_add(1);
                continue;
            }
            [reply] if reply.id > request.id => *reply,
            _ => {
                reconciliation.skipped_ambiguous = reconciliation.skipped_ambiguous.saturating_add(1);
                continue;
            }
        };
        match finalization(&rows.finalized, &reply.event_id) {
            Finalization::Completed => {}
            Finalization::NotCompleted => {
                reconciliation.skipped_unanswered = reconciliation.skipped_unanswered.saturating_add(1);
                continue;
            }
            Finalization::OtherReply => {
                reconciliation.skipped_ambiguous = reconciliation.skipped_ambiguous.saturating_add(1);
                continue;
            }
        }
        if !reply_only {
            reconciliation.turns.push(recovered_turn(request));
        }
        reconciliation.turns.push(recovered_turn(reply));
        reconciliation.recovered = reconciliation.recovered.saturating_add(1);
    }
    reconciliation
}

enum Finalization {
    /// A `completed` marker names this reply.
    Completed,
    /// No marker, or a marker of another status (cancelled, failed, silent).
    NotCompleted,
    /// A `completed` marker names another reply.
    OtherReply,
}

/// How the run's markers settle the reply `reply_event_id`.
fn finalization(markers: &[&MessageEvent], reply_event_id: &str) -> Finalization {
    let mut other_reply = false;
    for marker in markers {
        let Some(payload) = marker
            .raw_payload_json
            .as_deref()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
        else {
            continue;
        };
        if payload.get("status").and_then(serde_json::Value::as_str) != Some(COMPLETED) {
            continue;
        }
        if payload.get("assistant_event_id").and_then(serde_json::Value::as_str) == Some(reply_event_id) {
            return Finalization::Completed;
        }
        other_reply = true;
    }
    if other_reply {
        Finalization::OtherReply
    } else {
        Finalization::NotCompleted
    }
}

/// The record turn of a stored message row: its persisted text, time and
/// event id. Tool evidence is attached by the caller from the replay log.
fn recovered_turn(event: &MessageEvent) -> ChatTurn {
    let timestamp = chrono::DateTime::parse_from_rfc3339(&event.created_at).map_or_else(
        |_| {
            tracing::debug!("recovered turn has an unreadable row time; the load time is used");
            chrono::Utc::now()
        },
        |time| time.with_timezone(&chrono::Utc),
    );
    ChatTurn {
        role: event.role.clone(),
        content: event.content.clone(),
        timestamp,
        tool_calls: Vec::new(),
        context_handoff: false,
        tool_evidence: None,
        event_id: Some(event.event_id.clone()),
    }
}

/// The one line shown to the user after a load that recovered `recovered`
/// answered turns.
pub(super) fn recovered_turns_notice(recovered: usize) -> String {
    format!("Recovered {recovered} answered turn(s) from the event log: the last session save did not complete.")
}
