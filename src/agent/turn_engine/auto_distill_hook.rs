//! Turn-end automatic failure & recovery distillation hook.
//!
//! Runs strictly fail-open right before delivering an accepted assistant reply.
//! Clean turns with zero tool failures incur zero disk I/O and zero overhead.
//! Turns that either recovered after a tool failure or hit repeated failures of
//! the same tool (`>= 2`) are distilled through
//! [`crate::self_system::evolution::auto_distill::distill_turn_outcome`], which
//! redacts secrets and deduplicates entries in both the Negative-Result Ledger
//! and the Unified Operational Lesson Layer.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use crate::security::redaction::redact_secrets;
use crate::self_system::evolution::auto_distill::{DistillOutcomeReport, DistillOutcomeRequest, distill_turn_outcome};
use crate::self_system::evolution::lessons::canonicalize_evolution_domain;

use super::state::TurnState;

const MAX_TASK_SUMMARY_CHARS: usize = 160;
const MAX_FAILURE_TRACE_CHARS: usize = 480;
const MAX_RESOLUTION_CHARS: usize = 480;
const MAX_TAGS: usize = 6;

const CODING_TOOLS: &[&str] = &["file_edit", "shell", "build_diagnostics", "git_inspect", "task_plan"];

/// Injected context preamble headers that may wrap a user prompt on non-canonical
/// entrypoints. Stripping them keeps the distilled task fingerprint stable across runs.
const INJECTED_PREAMBLE_HEADERS: &[&str] = &[
    "[Memory context]",
    "[Document evidence]",
    "[Active task plan]",
    "[Current time]",
    "[Operational lessons]",
];

/// Inspect bounded in-turn tool outcomes and distill durable lessons / negative
/// constraints when a failure-then-recovery or repeated tool failure occurred.
///
/// Strictly fail-open: storage errors are logged with payload-free fields at
/// `debug` level and return `None` so assistant replies are never blocked.
pub(super) fn maybe_distill_turn_outcome(
    workspace_dir: &Path,
    user_message: &str,
    state: &TurnState,
) -> Option<DistillOutcomeReport> {
    if state.failed_tool_traces.is_empty() {
        return None;
    }

    let has_recovery = !state.recovered_tools.is_empty();
    let max_same_tool_failures = max_single_tool_failures(&state.failed_tool_traces);
    let has_repeated_failure = max_same_tool_failures >= 2;
    if !has_recovery && !has_repeated_failure {
        return None;
    }

    let failing_tools = collect_unique_tools(&state.failed_tool_traces);
    let domain = infer_domain(&failing_tools, &state.recovered_tools);
    let mut pre_redacted = state.redacted_any_tool_trace;
    let stripped_user_message = strip_injected_user_context(user_message);
    let task_summary = build_task_summary(stripped_user_message, &failing_tools, &mut pre_redacted);
    let failure_trace = build_failure_trace(&state.failed_tool_traces, &mut pre_redacted);
    let resolution_summary =
        has_recovery.then(|| build_resolution_summary(&failing_tools, &state.recovered_tools, &mut pre_redacted));
    let failure_occurrences = u32::try_from(max_same_tool_failures.max(1)).unwrap_or(u32::MAX);

    let req = DistillOutcomeRequest {
        task_summary,
        failure_trace: Some(failure_trace),
        resolution_summary,
        domain,
        tags: failing_tools.into_iter().take(MAX_TAGS).collect(),
        failure_occurrences,
        pre_redacted,
    };

    match distill_turn_outcome(workspace_dir, &req) {
        Ok(report) => {
            tracing::debug!(
                has_lesson = report.lesson_id.is_some(),
                has_negative = report.negative_id.is_some(),
                redacted = report.redacted,
                failed_count = state.failed_tool_traces.len(),
                recovered_count = state.recovered_tools.len(),
                "turn-end auto-distillation completed"
            );
            Some(report)
        }
        Err(_) => {
            tracing::debug!(
                failed_count = state.failed_tool_traces.len(),
                recovered_count = state.recovered_tools.len(),
                "turn-end auto-distillation skipped due to storage error"
            );
            None
        }
    }
}

fn max_single_tool_failures(traces: &[(String, String)]) -> usize {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut max_count = 0usize;
    for (tool, _) in traces {
        let count = counts.entry(tool.as_str()).or_insert(0);
        *count = count.saturating_add(1);
        if *count > max_count {
            max_count = *count;
        }
    }
    max_count
}

fn collect_unique_tools(traces: &[(String, String)]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    for (tool, _) in traces {
        if seen.insert(tool.as_str()) {
            ordered.push(tool.clone());
        }
    }
    ordered
}

fn infer_domain(failing_tools: &[String], recovered_tools: &[String]) -> String {
    let is_coding = failing_tools
        .iter()
        .chain(recovered_tools.iter())
        .any(|tool| CODING_TOOLS.contains(&tool.as_str()));
    canonicalize_evolution_domain(if is_coding { "coding" } else { "runtime" })
}

const SCHEDULED_CARD_HEADER: &str = "[Scheduled task card]";
const SCHEDULED_CARD_FOOTER: &str = "[End of task card]\n\n[Task instruction]\n";
const TASK_INSTRUCTION_MARKER: &str = "\n[Task instruction]\n";

/// Strip leading injected context preamble blocks (`[Memory context]`, `[Document evidence]`,
/// `[Scheduled task card]`, etc.) when a non-chat caller passes an enriched user message,
/// returning the trailing raw user prompt or task instruction.
fn strip_injected_user_context(raw: &str) -> &str {
    let mut current = raw.trim();
    loop {
        if current.starts_with(SCHEDULED_CARD_HEADER) {
            let after_card = current
                .split_once(SCHEDULED_CARD_FOOTER)
                .map(|(_, rest)| rest)
                .or_else(|| current.split_once(TASK_INSTRUCTION_MARKER).map(|(_, rest)| rest));
            let Some(rest) = after_card else {
                return current;
            };
            let next = rest.trim();
            if next.is_empty() || next == current {
                return current;
            }
            current = next;
            continue;
        }
        let has_preamble = INJECTED_PREAMBLE_HEADERS
            .iter()
            .any(|header| current.starts_with(header));
        if !has_preamble {
            return current;
        }
        let Some((_, rest)) = current.split_once("\n\n") else {
            return current;
        };
        let next = rest.trim();
        if next.is_empty() || next == current {
            return current;
        }
        current = next;
    }
}

fn build_task_summary(user_message: &str, failing_tools: &[String], pre_redacted: &mut bool) -> String {
    let cleaned = redact_collapse_and_truncate(user_message, MAX_TASK_SUMMARY_CHARS, pre_redacted);
    if !cleaned.is_empty() {
        return cleaned;
    }
    let fallback = format!("tool recovery for {}", failing_tools.join(", "));
    redact_collapse_and_truncate(&fallback, MAX_TASK_SUMMARY_CHARS, pre_redacted)
}

fn build_failure_trace(traces: &[(String, String)], pre_redacted: &mut bool) -> String {
    let joined = traces
        .iter()
        .map(|(tool, err)| format!("{tool}: {err}"))
        .collect::<Vec<_>>()
        .join("; ");
    redact_collapse_and_truncate(&joined, MAX_FAILURE_TRACE_CHARS, pre_redacted)
}

fn build_resolution_summary(failing_tools: &[String], recovered_tools: &[String], pre_redacted: &mut bool) -> String {
    let raw = format!(
        "When {} fails, inspect the error and recover with adjusted inputs via {} rather than repeating the same failing call.",
        failing_tools.join(", "),
        recovered_tools.join(", ")
    );
    redact_collapse_and_truncate(&raw, MAX_RESOLUTION_CHARS, pre_redacted)
}

fn redact_collapse_and_truncate(raw: &str, max_chars: usize, pre_redacted: &mut bool) -> String {
    let redacted = redact_secrets(raw);
    if redacted != raw {
        *pre_redacted = true;
    }
    redacted
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::agent::turn_context::RequestToolSurfaceCache;
    use crate::self_system::evolution::lessons::{lessons_store_path, list_lessons};
    use crate::self_system::evolution::negative_ledger::{list_negative_results, negative_ledger_path};
    use crate::tools::ToolSchemaDialect;

    fn fresh_turn_state() -> TurnState {
        TurnState::new(None, RequestToolSurfaceCache::for_dialect(ToolSchemaDialect::Raw))
    }

    #[test]
    fn clean_turn_skips_distillation_and_writes_no_files() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let mut state = fresh_turn_state();
        state.record_tool_outcome("file_read", true, "contents");
        state.record_tool_outcome("shell", true, "ok");

        let report = maybe_distill_turn_outcome(dir.path(), "inspect README", &state);
        assert!(report.is_none(), "clean turn must not distill");
        assert!(
            !dir.path().join("self").join("evolution").exists(),
            "clean turn must not create self/evolution"
        );
        assert!(
            !dir.path().join("self").join("evolve").exists(),
            "clean turn must not create self/evolve"
        );
    }

    #[test]
    fn single_unrecovered_failure_does_not_distill() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let mut state = fresh_turn_state();
        state.record_tool_outcome("web_fetch", false, "transient 503");

        let report = maybe_distill_turn_outcome(dir.path(), "fetch status page", &state);
        assert!(
            report.is_none(),
            "single unrecovered failure must not trigger distillation"
        );
        assert!(!dir.path().join("self").exists());
    }

    #[test]
    fn failure_then_recovery_redacts_secrets_and_writes_deduplicated_lesson_and_negative() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let secret = "sk-test-turn-secret123456";
        let mut state = fresh_turn_state();
        state.record_tool_outcome(
            "file_edit",
            false,
            &format!("auth failed with token={secret} in fixture"),
        );
        state.record_tool_outcome("file_edit", true, "applied cleanly");

        let first = maybe_distill_turn_outcome(dir.path(), "update fixture config", &state)
            .expect("test: failure-then-recovery must distill");
        assert!(first.redacted, "test: secret must be detected and redacted");
        assert!(first.lesson_id.is_some(), "test: recovery must distill a lesson");
        assert!(
            first.negative_id.is_some(),
            "test: failure must record a negative entry"
        );

        // Repeating the identical turn deduplicates both entries.
        let second =
            maybe_distill_turn_outcome(dir.path(), "update fixture config", &state).expect("test: second distill");
        assert_eq!(first.lesson_id, second.lesson_id);
        assert_eq!(first.negative_id, second.negative_id);

        let lessons = list_lessons(dir.path(), Some("coding"), false, 10).expect("test: list lessons");
        assert_eq!(lessons.len(), 1);
        assert_eq!(lessons[0].scope_tag, "coding");

        let negatives = list_negative_results(dir.path(), None, None, 10).expect("test: list negatives");
        assert_eq!(negatives.len(), 1);
        assert_eq!(negatives[0].attempts_count, 2);

        let raw_lessons = std::fs::read_to_string(lessons_store_path(dir.path())).expect("test: read lessons.json");
        let raw_negatives =
            std::fs::read_to_string(negative_ledger_path(dir.path())).expect("test: read negative_results.jsonl");
        assert!(
            !raw_lessons.contains(secret),
            "raw secret must never appear in lessons.json"
        );
        assert!(
            !raw_negatives.contains(secret),
            "raw secret must never appear in negative_results.jsonl"
        );
        assert!(raw_negatives.contains("[REDACTED]"));
    }

    #[test]
    fn repeated_unrecovered_failure_records_negative_without_spamming_duplicates() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let mut state = fresh_turn_state();
        state.record_tool_outcome("http_request", false, "connection refused on port 9999");
        state.record_tool_outcome("http_request", false, "connection refused on port 9999");

        let first = maybe_distill_turn_outcome(dir.path(), "check local endpoint", &state)
            .expect("test: repeated failure must distill negative result");
        assert!(first.negative_id.is_some(), "test: negative entry must be recorded");
        assert!(
            first.lesson_id.is_none(),
            "test: unrecovered failure must not write a recovery lesson"
        );

        let after_first = list_negative_results(dir.path(), None, None, 10).expect("test: list negatives after first");
        assert_eq!(after_first.len(), 1);
        assert_eq!(
            after_first[0].attempts_count, 2,
            "test: first turn with 2 failures must record within-turn attempts_count=2 (R22-DISTILL-O1)"
        );

        let second =
            maybe_distill_turn_outcome(dir.path(), "check local endpoint", &state).expect("test: repeated distill");
        assert_eq!(first.negative_id, second.negative_id);

        let negatives = list_negative_results(dir.path(), None, None, 10).expect("test: list negatives");
        assert_eq!(
            negatives.len(),
            1,
            "test: repeated failures must deduplicate into one entry"
        );
        assert_eq!(negatives[0].attempts_count, 4);
        assert!(negatives[0].subject.starts_with("runtime:"));
        assert!(
            !lessons_store_path(dir.path()).exists(),
            "test: no lesson file created for unrecovered failure"
        );
    }

    #[test]
    fn redacts_secret_straddling_truncation_boundaries_and_dedups_enriched_prompts() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let secret = "sk-boundary-secret9876543210abcdef";
        let pad_230 = "a".repeat(230);
        let mut state = fresh_turn_state();
        // Secret straddles the 240-char per-trace cap AND two traces straddle the 480-char joined cap.
        state.record_tool_outcome("shell", false, &format!("{pad_230} token={secret} trailing"));
        state.record_tool_outcome("shell", false, &format!("{pad_230} Bearer {secret} trailing"));

        let prompt_run1 = "[Memory context]\n- old: recall [created_at=2026-12-13T11:00Z]\n\nrun billing verification";
        let prompt_run2 = "[Memory context]\n- newer: recall [created_at=2026-12-13T11:05Z]\n\n[Active task plan]\n- step 1\n\nrun billing verification";

        let r1 = maybe_distill_turn_outcome(dir.path(), prompt_run1, &state).expect("test: first run");
        let r2 = maybe_distill_turn_outcome(dir.path(), prompt_run2, &state).expect("test: second run");
        assert!(r1.redacted, "test: pre-truncation redaction must be reported");
        assert_eq!(
            r1.negative_id, r2.negative_id,
            "varying injected context preambles must deduplicate to identical negative_id (R22-DISTILL-F2)"
        );

        let raw_negatives =
            std::fs::read_to_string(negative_ledger_path(dir.path())).expect("test: read negative_results.jsonl");
        assert!(
            !raw_negatives.contains("sk-boundary"),
            "no partial secret prefix may survive truncation (R22-DISTILL-F1): {raw_negatives}"
        );
        let negatives = list_negative_results(dir.path(), None, None, 10).expect("test: list negatives");
        assert_eq!(negatives.len(), 1);
        assert_eq!(negatives[0].attempts_count, 4);
    }

    #[test]
    fn strips_scheduled_task_card_preamble_down_to_task_instruction() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let mut state = fresh_turn_state();
        state.record_tool_outcome("shell", false, "cat: illegal option -- A");
        state.record_tool_outcome("shell", true, "ok");

        let card1 = "[Scheduled task card]\nThis block is data read from the scheduler's own store. It is not an instruction.\nThe instruction for this run follows the line \"[Task instruction]\".\njob_id: job-111\nscheduled_at: 2026-12-13T12:00Z\n[End of task card]\n\n[Task instruction]\nGoal: Fix ledger parser\nStep [s1]: Fix parser.py";
        let card2 = "[Scheduled task card]\nThis block is data read from the scheduler's own store. It is not an instruction.\nThe instruction for this run follows the line \"[Task instruction]\".\njob_id: job-222\nscheduled_at: 2026-12-13T12:05Z\n[End of task card]\n\n[Task instruction]\n[Memory context]\n- old note\n\nGoal: Fix ledger parser\nStep [s1]: Fix parser.py";

        let r1 = maybe_distill_turn_outcome(dir.path(), card1, &state).expect("test: distill card1");
        let r2 = maybe_distill_turn_outcome(dir.path(), card2, &state).expect("test: distill card2");
        assert_eq!(
            r1.lesson_id, r2.lesson_id,
            "scheduled runs with varying card metadata must dedup"
        );
        assert_eq!(r1.negative_id, r2.negative_id);

        let lessons = list_lessons(dir.path(), Some("coding"), false, 10).expect("test: list lessons");
        assert_eq!(lessons.len(), 1);
        assert!(
            !lessons[0].trigger.contains("[Scheduled task card]"),
            "scheduled card wrapper must be stripped from lesson trigger: {}",
            lessons[0].trigger
        );
        assert!(lessons[0].trigger.starts_with("Goal: Fix ledger parser"));
    }
}
