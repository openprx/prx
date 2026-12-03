//! The lossy fold: when a `switch` could not write an exact handoff and the
//! request was trimmed instead, the same cut becomes the session's new starting
//! history, so the next request, the next turn and the next process do not
//! overflow and trim again.
//!
//! The fold drops the oldest acknowledged turns of the canonical history (never
//! the system prompt, the newest leading handoff, the live request, this
//! turn's rounds or a refresh aside) until it covers what the trim saved. It is
//! recorded as one `context.compaction.folded` row naming the folded range and
//! adopted through the durable-compaction path a switch uses. The folded rows
//! stay in the transcript log; no handoff note points at them.

use crate::agent::document_ingest::DocumentIngestRuntime;
use crate::agent::turn_history::CanonicalHistory;
use uuid::Uuid;

/// Event type of the row a lossy fold leaves in the log.
pub(crate) const CONTEXT_COMPACTION_FOLDED_EVENT_TYPE: &str = "context.compaction.folded";

/// What one lossy fold removed from the canonical history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LossyFold {
    /// The folded user and assistant messages.
    pub(crate) dropped_messages: usize,
    /// The provider-view weight of the folded messages.
    pub(crate) dropped_tokens: usize,
    /// The first stored event id of the folded range, when it has one.
    pub(crate) first_event_id: Option<String>,
    /// The last stored event id of the folded range, when it has one.
    pub(crate) last_event_id: Option<String>,
    /// The index of the first folded message in the history before the fold.
    pub(crate) start: usize,
    /// The exclusive end index of the folded range in the history before the fold.
    pub(crate) end: usize,
    /// Short deterministic digest of the folded range (`guard.replaced_hash` prefix).
    pub(crate) range_hash: String,
}

/// Whether a degraded trim with this reason becomes a lossy fold: only when no
/// exact handoff could be built or written. A spent switch, nothing foldable,
/// a request already under the limit and a handoff that was still over the
/// limit never fold.
pub(crate) fn folds_on(reason: &str) -> bool {
    matches!(reason, "handoff_unavailable" | "handoff_failed")
}

/// The fewest leading weights whose sum reaches `needed`, or `None` when all of
/// them together fall short. `Some(0)` when nothing is needed. (The switch's
/// own rule, kept local so the switch module stays its own.)
fn leading_count_covering(weights: &[usize], needed: usize) -> Option<usize> {
    let mut covered = 0usize;
    for (index, weight) in weights.iter().enumerate() {
        if covered >= needed {
            return Some(index);
        }
        covered = covered.saturating_add(*weight);
    }
    (covered >= needed).then_some(weights.len())
}

/// `excess` tokens of the planning total, expressed in provider weight units
/// (the switch's own conversion).
fn excess_in_weight_units(excess: usize, planning_total: usize, weights: &[usize]) -> usize {
    if planning_total == 0 {
        return excess;
    }
    let weight_total = weights.iter().fold(0u128, |sum, weight| {
        sum.saturating_add(u128::try_from(*weight).unwrap_or(u128::MAX))
    });
    let scaled = u128::try_from(excess).unwrap_or(u128::MAX).saturating_mul(weight_total)
        / u128::try_from(planning_total).unwrap_or(u128::MAX);
    usize::try_from(scaled).unwrap_or(usize::MAX)
}

/// The fold of `canonical` that covers what a lossy trim saved:
/// `planning_before` and `planning_after` are the planning tokens
/// ([`crate::agent::context_budget::planning_history_tokens`]) of the provider
/// view before the trim and of the trimmed view, measured as the switch
/// measures its excess. Returns
/// the folded copy and what it removed, or `None` when nothing acknowledged
/// can fold (the trim saved nothing, or only the request and this turn's
/// rounds are there).
pub(crate) fn fold_lossy(
    canonical: &CanonicalHistory,
    planning_before: usize,
    planning_after: usize,
) -> Option<(CanonicalHistory, LossyFold)> {
    let messages = canonical.messages();
    let mut start = usize::from(messages.first().is_some_and(|message| message.role == "system"));
    // The newest handoff stays: its chain and its lookup remain valid.
    if messages
        .get(start)
        .is_some_and(crate::agent::compaction::is_context_handoff_message)
    {
        start = start.saturating_add(1);
    }
    let first_unacknowledged = (start..messages.len())
        .find(|index| !canonical.is_acknowledged(*index))
        .unwrap_or(messages.len());
    let limit = crate::agent::history::latest_user_query_index(messages)
        .map_or(first_unacknowledged, |request| request.min(first_unacknowledged));
    if limit <= start {
        return None;
    }
    let excess = planning_before.saturating_sub(planning_after);
    let weights = canonical.provider_weights();
    let excess = excess_in_weight_units(excess, planning_before, &weights);
    let region = weights.get(start..limit).unwrap_or_default();
    let count = leading_count_covering(region, excess).unwrap_or(region.len());
    if count == 0 {
        return None;
    }
    // The kept history starts on a user turn, so a later content match never
    // faces a reply whose question was folded.
    let mut end = start.saturating_add(count);
    while end < limit && messages.get(end).is_some_and(|message| message.role != "user") {
        end = end.saturating_add(1);
    }
    let guard = crate::agent::compaction::compaction_patch_guard_for(messages, start, end)?;
    let folded_range = messages.get(start..end).unwrap_or_default();
    let dropped_messages = folded_range
        .iter()
        .filter(|message| matches!(message.role.as_str(), "user" | "assistant"))
        .count();
    let dropped_tokens = weights
        .get(start..end)
        .unwrap_or_default()
        .iter()
        .fold(0usize, |total, weight| total.saturating_add(*weight));
    let recorded = canonical.recorded_event_ids();
    let folded_ids = recorded.get(start..end).unwrap_or_default();
    let first_event_id = folded_ids.iter().find_map(|ids| ids.first().cloned());
    let last_event_id = folded_ids.iter().rev().find_map(|ids| ids.last().cloned());
    let range_hash: String = guard.replaced_hash.chars().take(16).collect();
    let patch = crate::agent::turn_contracts::CompactionPatch {
        replacement: Vec::new(),
        append_after: Vec::new(),
        guard,
    };
    let mut folded = canonical.clone();
    if let Err(error) = folded.apply_patch(&patch) {
        let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
        tracing::warn!(
            error_len,
            error_sha256,
            "lossy fold does not describe its canonical history; nothing folded"
        );
        return None;
    }
    Some((
        folded,
        LossyFold {
            dropped_messages,
            dropped_tokens,
            first_event_id,
            last_event_id,
            start,
            end,
            range_hash,
        },
    ))
}

fn fold_range_key(fold: &LossyFold) -> String {
    fold.first_event_id.clone().unwrap_or_else(|| {
        format!(
            "{}-{}-{}-{}",
            fold.start, fold.end, fold.dropped_messages, fold.range_hash
        )
    })
}

/// Record `fold` as one `context.compaction.folded` row of the session and log
/// it. `true` when the row landed or there is no durable scope to write it to
/// (the fold is then logged only); `false` when the write failed, and the
/// caller must not adopt the fold (a switch is not adopted without its row
/// either).
pub(crate) async fn record_lossy_fold(
    audit: Option<&DocumentIngestRuntime>,
    trigger: &'static str,
    reason: &'static str,
    fold: &LossyFold,
) -> bool {
    if let Some(audit) = audit {
        let range_key = fold_range_key(fold);
        let detail = serde_json::json!({
            "trigger": trigger,
            "reason": reason,
            "dropped_messages": fold.dropped_messages,
            "dropped_tokens": fold.dropped_tokens,
            "first_event_id": fold.first_event_id,
            "last_event_id": fold.last_event_id,
        });
        if let Err(error) = audit
            .memory
            .append_message_event(crate::memory::MessageEventInput {
                agent_partition: audit.agent_partition.clone(),
                event_id: Some(Uuid::new_v4().to_string()),
                idempotency_key: Some(format!("context-compaction-folded:{}:{range_key}", audit.turn_key)),
                workspace_id: audit.workspace_id.clone(),
                owner_id: audit.owner_id.clone(),
                source: "context_switch".into(),
                channel: audit.channel.clone(),
                session_key: audit.session_key.clone(),
                parent_session_key: audit.legacy_session_key.clone(),
                run_id: None,
                parent_run_id: None,
                agent_id: audit.agent_id.clone(),
                persona_id: audit.persona_id.clone(),
                sender: Some("context_switch".to_string()),
                recipient: audit.sender.clone(),
                role: "event".to_string(),
                event_type: CONTEXT_COMPACTION_FOLDED_EVENT_TYPE.to_string(),
                subject: audit
                    .session_key
                    .as_ref()
                    .map(|key| crate::memory::MessageEventSubject::Conversation(key.clone())),
                goal_id: None,
                causation_event_id: fold.last_event_id.clone(),
                correlation_id: audit.source_message_event_id.clone(),
                attempt_id: None,
                lease_epoch: None,
                config_generation_id: audit.config_generation_id,
                config_source_revision: audit.config_source_revision.clone(),
                content: format!(
                    "context folded without a handoff: {} older messages dropped from the session ({reason})",
                    fold.dropped_messages
                ),
                raw_payload_json: Some(detail.to_string()),
                visibility: audit.visibility.clone(),
            })
            .await
        {
            let (error_len, error_sha256) = crate::agent::diagnostics::error_log_digest(&error);
            tracing::warn!(
                error_len,
                error_sha256,
                trigger,
                reason,
                "context fold row could not be written; the session keeps its history and this request stays trimmed"
            );
            return false;
        }
    }
    tracing::warn!(
        trigger,
        reason,
        dropped_messages = fold.dropped_messages,
        dropped_tokens = fold.dropped_tokens,
        "context folded without a handoff; the session continues from the folded history"
    );
    true
}

/// Fold `canonical` in place after a degraded lossy trim whose reason folds
/// ([`folds_on`]): the fold is computed, recorded ([`record_lossy_fold`]) and
/// only then applied. Returns the history before the fold (for the report to
/// the session authority) and what the fold removed; `None` leaves
/// `canonical` unchanged.
pub(crate) async fn adopt_lossy_fold(
    canonical: &mut CanonicalHistory,
    planning_before: usize,
    planning_after: usize,
    audit: Option<&DocumentIngestRuntime>,
    trigger: &'static str,
    reason: &'static str,
) -> Option<(CanonicalHistory, LossyFold)> {
    if !folds_on(reason) {
        return None;
    }
    let (folded, fold) = fold_lossy(canonical, planning_before, planning_after)?;
    if !record_lossy_fold(audit, trigger, reason, &fold).await {
        return None;
    }
    Some((std::mem::replace(canonical, folded), fold))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_lossy_folds_without_event_ids_have_distinct_range_keys() {
        let mut history = CanonicalHistory::from_acknowledged_with_request(
            Some("sys"),
            [
                ("user", "first question with enough tokens to fold"),
                ("assistant", "first answer with enough tokens to fold"),
                ("user", "second question with enough tokens to fold"),
                ("assistant", "second answer with enough tokens to fold"),
                ("user", "live request"),
            ],
            4,
        );
        let (after_first, first_fold) = fold_lossy(&history, 100, 80).expect("test: first fold");
        assert!(first_fold.first_event_id.is_none());
        let first_key = fold_range_key(&first_fold);
        // Re-computing on the same canonical history yields the identical deterministic key.
        let (_, first_repeat) = fold_lossy(&history, 100, 80).expect("test: first fold repeat");
        assert_eq!(first_key, fold_range_key(&first_repeat));

        history = after_first;
        let (_, second_fold) = fold_lossy(&history, 100, 80).expect("test: second fold");
        assert!(second_fold.first_event_id.is_none());
        let second_key = fold_range_key(&second_fold);
        assert_eq!(first_fold.start, second_fold.start);
        assert_ne!(
            first_key, second_key,
            "two distinct folds in the same turn must not collide on idempotency_key"
        );
    }
}
