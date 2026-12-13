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

use crate::self_system::evolution::auto_distill::{DistillOutcomeReport, DistillOutcomeRequest, distill_turn_outcome};

use super::state::TurnState;

const MAX_TASK_SUMMARY_CHARS: usize = 160;
const MAX_FAILURE_TRACE_CHARS: usize = 480;
const MAX_RESOLUTION_CHARS: usize = 480;
const MAX_TAGS: usize = 6;

const CODING_TOOLS: &[&str] = &["file_edit", "shell", "build_diagnostics", "git_inspect", "task_plan"];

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
    let has_repeated_failure = has_repeated_tool_failure(&state.failed_tool_traces);
    if !has_recovery && !has_repeated_failure {
        return None;
    }

    let failing_tools = collect_unique_tools(&state.failed_tool_traces);
    let domain = infer_domain(&failing_tools, &state.recovered_tools);
    let task_summary = build_task_summary(user_message, &failing_tools);
    let failure_trace = build_failure_trace(&state.failed_tool_traces);
    let resolution_summary = has_recovery.then(|| build_resolution_summary(&failing_tools, &state.recovered_tools));

    let req = DistillOutcomeRequest {
        task_summary,
        failure_trace: Some(failure_trace),
        resolution_summary,
        domain: domain.to_owned(),
        tags: failing_tools.into_iter().take(MAX_TAGS).collect(),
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

fn has_repeated_tool_failure(traces: &[(String, String)]) -> bool {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for (tool, _) in traces {
        let count = counts.entry(tool.as_str()).or_insert(0);
        *count = count.saturating_add(1);
        if *count >= 2 {
            return true;
        }
    }
    false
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

fn infer_domain(failing_tools: &[String], recovered_tools: &[String]) -> &'static str {
    let is_coding = failing_tools
        .iter()
        .chain(recovered_tools.iter())
        .any(|tool| CODING_TOOLS.contains(&tool.as_str()));
    if is_coding { "coding" } else { "runtime" }
}

fn build_task_summary(user_message: &str, failing_tools: &[String]) -> String {
    let cleaned = collapse_and_truncate(user_message, MAX_TASK_SUMMARY_CHARS);
    if !cleaned.is_empty() {
        return cleaned;
    }
    let fallback = format!("tool recovery for {}", failing_tools.join(", "));
    collapse_and_truncate(&fallback, MAX_TASK_SUMMARY_CHARS)
}

fn build_failure_trace(traces: &[(String, String)]) -> String {
    let joined = traces
        .iter()
        .map(|(tool, err)| format!("{tool}: {err}"))
        .collect::<Vec<_>>()
        .join("; ");
    collapse_and_truncate(&joined, MAX_FAILURE_TRACE_CHARS)
}

fn build_resolution_summary(failing_tools: &[String], recovered_tools: &[String]) -> String {
    let raw = format!(
        "When {} fails, inspect the error and recover with adjusted inputs via {} rather than repeating the same failing call.",
        failing_tools.join(", "),
        recovered_tools.join(", ")
    );
    collapse_and_truncate(&raw, MAX_RESOLUTION_CHARS)
}

fn collapse_and_truncate(raw: &str, max_chars: usize) -> String {
    raw.split_whitespace()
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

        let second =
            maybe_distill_turn_outcome(dir.path(), "check local endpoint", &state).expect("test: repeated distill");
        assert_eq!(first.negative_id, second.negative_id);

        let negatives = list_negative_results(dir.path(), None, None, 10).expect("test: list negatives");
        assert_eq!(
            negatives.len(),
            1,
            "test: repeated failures must deduplicate into one entry"
        );
        assert_eq!(negatives[0].attempts_count, 2);
        assert!(negatives[0].subject.starts_with("runtime:"));
        assert!(
            !lessons_store_path(dir.path()).exists(),
            "test: no lesson file created for unrecovered failure"
        );
    }
}
