//! Turn-end automatic failure & recovery distillation hook.
//!
//! Runs strictly fail-open right before delivering an accepted assistant reply.
//! Clean turns with zero tool failures and no injected lessons incur zero disk I/O
//! and zero overhead. Turns that genuinely recovered from a tool failure (same tool
//! with adjusted inputs or a known paired recovery tool on the same target/error
//! class) distill structured, redacted recovery evidence into the Unified Operational
//! Lesson Layer, while unrecovered repeated failures (`>= 2`) stay strictly in the
//! Negative-Result Ledger without creating fake positive lessons.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::agent::history::latest_user_query_index;
use crate::agent::turn_contracts::TOOL_RESULTS_PREFIX;
use crate::providers::ChatMessage;
use crate::security::redaction::{REDACTED, is_credential_key, redact_secrets};
use crate::self_system::evolution::auto_distill::DistillOutcomeReport;
use crate::self_system::evolution::lessons::{
    LessonRecoveryDetails, LessonSource, RecordLessonInput, canonicalize_evolution_domain, extract_injected_lesson_ids,
    map_evolution_domain_to_negative, record_attributed_lesson_outcome, record_lesson_with_details,
};
use crate::self_system::evolution::negative_ledger::{
    NegativeOutcomeKind, RecordNegativeResultInput, record_negative_result_with_count,
};

use super::state::TurnState;

const MAX_TASK_SUMMARY_CHARS: usize = 160;
const MAX_FAILURE_TRACE_CHARS: usize = 480;
const MAX_RESOLUTION_CHARS: usize = 480;
const MAX_PARAM_VALUE_CHARS: usize = 96;
const MAX_PARAM_DIFF_CHARS: usize = 240;
const MAX_OUTPUT_SUMMARY_CHARS: usize = 240;
const MAX_TAGS: usize = 6;
const MAX_RECORDED_EVIDENCE_HASHES: usize = 256;

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

const CODING_TOOLS: &[&str] = &[
    "file_edit",
    "file_write",
    "edit_file",
    "write_file",
    "apply_patch",
    "shell",
    "build_diagnostics",
    "git_inspect",
    "task_plan",
];

const TARGET_PARAM_KEYS: &[&str] = &[
    "path",
    "file_path",
    "file",
    "target_path",
    "url",
    "workdir",
    "directory",
    "dir",
];

/// Injected context preamble headers that may wrap a user prompt on non-canonical
/// entrypoints. Stripping them keeps the distilled task fingerprint stable across runs.
const INJECTED_PREAMBLE_HEADERS: &[&str] = &[
    "[Memory context]",
    "[Document evidence]",
    "[Active task plan]",
    "[Current time]",
    "[Operational lessons]",
    "[Learned lessons]",
];

const SCHEDULED_CARD_HEADER: &str = "[Scheduled task card]";
const SCHEDULED_CARD_FOOTER: &str = "[End of task card]\n\n[Task instruction]\n";
const TASK_INSTRUCTION_MARKER: &str = "\n[Task instruction]\n";

/// Structured, redacted trace of a single tool invocation captured within a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ToolTurnTrace {
    pub(super) tool_name: String,
    pub(super) error_class: Option<String>,
    pub(super) redacted_input_params: BTreeMap<String, String>,
    pub(super) succeeded: bool,
    pub(super) redacted_output_summary: Option<String>,
    pub(super) had_redaction: bool,
}

impl ToolTurnTrace {
    /// Construct a redacted [`ToolTurnTrace`] from raw tool inputs and output/error text.
    pub(super) fn from_raw(
        tool_name: &str,
        arguments: &serde_json::Value,
        succeeded: bool,
        output_or_error: &str,
    ) -> Self {
        let mut had_redaction = false;
        let redacted_input_params = summarize_redacted_params(arguments, &mut had_redaction);
        let redacted_output = redact_secrets(output_or_error);
        if redacted_output != output_or_error {
            had_redaction = true;
        }
        let error_class = (!succeeded).then(|| classify_tool_error(tool_name, &redacted_output).to_owned());
        let summary = collapse_and_truncate(&redacted_output, MAX_OUTPUT_SUMMARY_CHARS);
        let redacted_output_summary = (!summary.is_empty()).then_some(summary);
        Self {
            tool_name: tool_name.trim().to_owned(),
            error_class,
            redacted_input_params,
            succeeded,
            redacted_output_summary,
            had_redaction,
        }
    }
}

/// A causally attributed recovery pairing a failing tool call with the later
/// succeeding call that actually resolved it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AttributedRecovery {
    pub(super) failing_tool: String,
    pub(super) recovery_tool: String,
    pub(super) error_class: String,
    pub(super) effective_param_diff: Option<String>,
    pub(super) recovery_evidence: String,
}

/// Structured distillation input for a completed turn.
#[derive(Clone, Debug)]
pub(super) struct StructuredTurnDistillInput<'a> {
    pub(super) user_message: &'a str,
    pub(super) traces: &'a [ToolTurnTrace],
    pub(super) injected_lesson_ids: &'a [String],
    pub(super) evidence_hash: Option<&'a str>,
    pub(super) pre_redacted: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct DistillEvidenceDedupStore {
    schema_version: u32,
    evidence_hashes: Vec<String>,
}

/// Inspect bounded in-turn tool outcomes and turn history to distill durable lessons,
/// record negative results, and attribute outcomes strictly to injected `lesson_id`s.
///
/// Strictly fail-open: storage errors are logged with payload-free fields at
/// `debug` level and return `None` so assistant replies are never blocked.
pub(super) fn maybe_distill_turn_from_history(
    workspace_dir: &Path,
    user_message: &str,
    state: &TurnState,
    history: &[ChatMessage],
) -> Option<DistillOutcomeReport> {
    let injected_lesson_ids = extract_injected_lesson_ids_from_history(history);
    let traces = extract_turn_tool_traces(history, state);
    if traces.is_empty() && injected_lesson_ids.is_empty() {
        return None;
    }

    let turn_start = latest_user_query_index(history).unwrap_or(0);
    let stripped_user = strip_injected_user_context(user_message);
    let assistant_tail_len = history
        .last()
        .filter(|msg| msg.role == "assistant")
        .map_or(0, |msg| msg.content.len());
    let evidence_hash = compute_turn_evidence_hash(turn_start, stripped_user, &traces, assistant_tail_len);

    distill_turn_with_traces(
        workspace_dir,
        &StructuredTurnDistillInput {
            user_message,
            traces: &traces,
            injected_lesson_ids: &injected_lesson_ids,
            evidence_hash: Some(&evidence_hash),
            pre_redacted: state.redacted_any_tool_trace,
        },
    )
}

/// Inspect bounded in-turn tool outcomes stored on [`TurnState`] when full message
/// history is not provided.
///
/// Preserves zero disk I/O on clean turns and enforces strict causal recovery rules.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn maybe_distill_turn_outcome(
    workspace_dir: &Path,
    user_message: &str,
    state: &TurnState,
) -> Option<DistillOutcomeReport> {
    if state.failed_tool_traces.is_empty() {
        return None;
    }
    let traces = traces_from_turn_state(state);
    distill_turn_with_traces(
        workspace_dir,
        &StructuredTurnDistillInput {
            user_message,
            traces: &traces,
            injected_lesson_ids: &[],
            evidence_hash: None,
            pre_redacted: state.redacted_any_tool_trace,
        },
    )
}

/// Core structured turn distillation and lesson outcome attribution entry point.
pub(super) fn distill_turn_with_traces(
    workspace_dir: &Path,
    input: &StructuredTurnDistillInput<'_>,
) -> Option<DistillOutcomeReport> {
    let stripped_user_message = strip_injected_user_context(input.user_message);
    let (recoveries, unrecovered_failure_indices) = analyze_causal_recoveries(input.traces);

    // Attribute empirical outcomes strictly to lessons that were genuinely injected
    // into this turn's prompt context, deduplicated idempotently by `evidence_hash`.
    if !input.injected_lesson_ids.is_empty() && !input.traces.is_empty() {
        let attr_hash = input.evidence_hash.map_or_else(
            || compute_turn_evidence_hash(0, stripped_user_message, input.traces, 0),
            str::to_owned,
        );
        let turn_succeeded = unrecovered_failure_indices.is_empty();
        for lesson_id in input.injected_lesson_ids {
            let _ = record_attributed_lesson_outcome(
                workspace_dir,
                input.injected_lesson_ids,
                lesson_id,
                turn_succeeded,
                &attr_hash,
            );
        }
    }

    let failed_traces: Vec<&ToolTurnTrace> = input.traces.iter().filter(|trace| !trace.succeeded).collect();
    if failed_traces.is_empty() {
        return None;
    }

    let failed_count: usize = failed_traces.len();
    let recovered_count: usize = recoveries.len();
    let has_true_recovery = recovered_count > 0;
    let max_same_tool_failures = max_single_tool_failures_traces(&failed_traces);
    let has_repeated_failure = max_same_tool_failures >= 2;
    if !has_true_recovery && !has_repeated_failure {
        return None;
    }

    // Deduplicate repeated turn-level reports carrying the same `evidence_hash` so
    // duplicate reporting never inflates negative-ledger attempts or lesson counts.
    if let Some(ev_hash) = input.evidence_hash.map(str::trim).filter(|s| !s.is_empty())
        && has_recorded_distill_evidence(workspace_dir, ev_hash)
    {
        tracing::debug!(
            failed_count,
            recovered_count,
            "turn-end auto-distillation skipped duplicate evidence_hash"
        );
        return None;
    }

    let failing_tools = collect_unique_tools_from_traces(&failed_traces);
    let recovered_tools: Vec<String> = {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for rec in &recoveries {
            if seen.insert(rec.recovery_tool.as_str()) {
                out.push(rec.recovery_tool.clone());
            }
        }
        out
    };
    let domain = infer_domain(&failing_tools, &recovered_tools);

    let mut redacted: bool = input.pre_redacted || input.traces.iter().any(|trace| trace.had_redaction);
    let task_summary = build_task_summary(stripped_user_message, &failing_tools, &mut redacted);
    let failure_trace = build_failure_trace_from_traces(&failed_traces, &mut redacted);
    let failure_occurrences = u64::from(u32::try_from(max_same_tool_failures.max(1)).unwrap_or(u32::MAX));

    let clean_tags: Vec<String> = failing_tools.iter().take(MAX_TAGS).cloned().collect();
    let subject = if clean_tags.is_empty() {
        domain.clone()
    } else {
        format!("{}:{}", domain, clean_tags.join(","))
    };

    let negative_id = match record_negative_result_with_count(
        workspace_dir,
        &RecordNegativeResultInput {
            domain: map_evolution_domain_to_negative(&domain),
            subject,
            hypothesis: task_summary.clone(),
            outcome_kind: NegativeOutcomeKind::Rejected,
            reason: failure_trace,
        },
        failure_occurrences,
    ) {
        Ok(entry) => Some(entry.entry_id),
        Err(_) => {
            tracing::debug!(
                failed_count,
                recovered_count,
                "turn-end auto-distillation skipped due to negative ledger storage error"
            );
            return None;
        }
    };

    // Only write a positive lesson when a real causally attributed recovery occurred.
    let lesson_id = recoveries.last().and_then(|primary| {
        let guidance = build_attributed_resolution_guidance(primary, &mut redacted);
        let details = LessonRecoveryDetails {
            error_class: Some(primary.error_class.clone()),
            param_diff_summary: primary.effective_param_diff.clone(),
            recovery_evidence: Some(primary.recovery_evidence.clone()),
        };
        match record_lesson_with_details(
            workspace_dir,
            &RecordLessonInput {
                scope_tag: domain,
                source: LessonSource::RetryRecovery,
                trigger: task_summary,
                guidance,
                evidence_id: negative_id.clone(),
                ttl_days: None,
            },
            &details,
        ) {
            Ok(lesson) => Some(lesson.lesson_id),
            Err(_) => {
                tracing::debug!(
                    failed_count,
                    recovered_count,
                    "turn-end auto-distillation skipped lesson write due to storage error"
                );
                None
            }
        }
    });

    if let Some(ev_hash) = input.evidence_hash.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = mark_distill_evidence_recorded(workspace_dir, ev_hash);
    }

    let injected_lessons: usize = input.injected_lesson_ids.len();
    tracing::debug!(
        has_lesson = lesson_id.is_some(),
        has_negative = negative_id.is_some(),
        redacted,
        failed_count,
        recovered_count,
        injected_lessons,
        "turn-end auto-distillation completed"
    );

    Some(DistillOutcomeReport {
        lesson_id,
        negative_id,
        redacted,
    })
}

/// Extract all `[lesson:<lesson_id>]` markers from the turn's system messages and
/// any injected context preambles in `history`.
pub(super) fn extract_injected_lesson_ids_from_history(history: &[ChatMessage]) -> Vec<String> {
    let mut ids = Vec::new();
    for msg in history {
        if msg.role == "system"
            || (msg.role == "user"
                && INJECTED_PREAMBLE_HEADERS
                    .iter()
                    .any(|header| msg.content.contains(header)))
        {
            for id in extract_injected_lesson_ids(&msg.content) {
                if !ids.iter().any(|existing| existing == &id) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

/// Extract chronological [`ToolTurnTrace`] entries for the current turn from `history`,
/// reconciled with ground-truth execution outcomes recorded in [`TurnState`].
pub(super) fn extract_turn_tool_traces(history: &[ChatMessage], state: &TurnState) -> Vec<ToolTurnTrace> {
    let turn_start = latest_user_query_index(history).unwrap_or(0);
    let turn_slice = history.get(turn_start..).unwrap_or(history);

    let mut remaining_failures: Vec<(String, String)> = state.failed_tool_traces.clone();
    let mut remaining_shells: Vec<(String, bool)> = state.executed_shell_commands.clone();
    let mut pending_native: HashMap<String, (String, serde_json::Value)> = HashMap::new();
    let mut pending_prompt: Vec<(String, serde_json::Value)> = Vec::new();
    let mut traces = Vec::new();

    for msg in turn_slice {
        match msg.role.as_str() {
            "assistant" => {
                if let Ok(obj) = serde_json::from_str::<serde_json::Value>(&msg.content)
                    && let Some(calls) = obj.get("tool_calls").and_then(serde_json::Value::as_array)
                {
                    for call in calls {
                        let id = call.get("id").and_then(serde_json::Value::as_str).unwrap_or("").trim();
                        let name = call
                            .get("name")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                            .trim();
                        if id.is_empty() || name.is_empty() {
                            continue;
                        }
                        let args = parse_tool_arguments(call.get("arguments"));
                        pending_native.insert(id.to_owned(), (name.to_owned(), args));
                    }
                } else if msg.content.contains("<tool_call") {
                    for (name, args) in parse_prompt_tool_calls(&msg.content) {
                        pending_prompt.push((name, args));
                    }
                }
            }
            "tool" => {
                if let Ok(obj) = serde_json::from_str::<serde_json::Value>(&msg.content) {
                    let call_id = obj
                        .get("tool_call_id")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let content = obj.get("content").and_then(serde_json::Value::as_str).unwrap_or("");
                    if let Some((tool_name, args)) = pending_native.remove(call_id) {
                        let succeeded = infer_call_succeeded(
                            &tool_name,
                            &args,
                            content,
                            &mut remaining_failures,
                            &mut remaining_shells,
                        );
                        traces.push(ToolTurnTrace::from_raw(&tool_name, &args, succeeded, content));
                    }
                }
            }
            "user" if msg.content.starts_with(TOOL_RESULTS_PREFIX) => {
                for (tool_name, content) in parse_prompt_tool_results(&msg.content) {
                    let args = take_matching_prompt_args(&mut pending_prompt, &tool_name);
                    let succeeded = infer_call_succeeded(
                        &tool_name,
                        &args,
                        &content,
                        &mut remaining_failures,
                        &mut remaining_shells,
                    );
                    traces.push(ToolTurnTrace::from_raw(&tool_name, &args, succeeded, &content));
                }
            }
            _ => {}
        }
    }

    if traces.is_empty() && !state.failed_tool_traces.is_empty() {
        return traces_from_turn_state(state);
    }
    traces
}

fn traces_from_turn_state(state: &TurnState) -> Vec<ToolTurnTrace> {
    let mut traces = Vec::with_capacity(state.failed_tool_traces.len() + state.recovered_tools.len());
    let empty_args = serde_json::Value::Object(serde_json::Map::new());
    for (tool, err) in &state.failed_tool_traces {
        let mut trace = ToolTurnTrace::from_raw(tool, &empty_args, false, err);
        if state.redacted_any_tool_trace {
            trace.had_redaction = true;
        }
        traces.push(trace);
    }
    for tool in &state.recovered_tools {
        traces.push(ToolTurnTrace::from_raw(tool, &empty_args, true, "succeeded"));
    }
    traces
}

/// Classify a redacted tool error snippet into a canonical error class.
pub(super) fn classify_tool_error(tool_name: &str, redacted_error: &str) -> &'static str {
    let lower = redacted_error.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("eperm")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("401")
        || lower.contains("403")
        || lower.contains("sandbox")
        || lower.contains("blocked by policy")
        || lower.contains("read-only file system")
        || lower.contains("auth failed")
        || lower.contains("authentication failed")
    {
        return "permission_or_sandbox";
    }
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("deadline exceeded") {
        return "timeout";
    }
    if lower.contains("edit_target_mismatch")
        || lower.contains("target not found")
        || lower.contains("old_text")
        || lower.contains("search block")
        || lower.contains("hunk failed")
        || lower.contains("patch does not apply")
        || lower.contains("multiple matches")
        || lower.contains("not unique")
        || lower.contains("mismatch")
    {
        return "edit_target_mismatch";
    }
    if lower.contains("no such file")
        || lower.contains("enoent")
        || lower.contains("file not found")
        || lower.contains("does not exist")
        || lower.contains("cannot find file")
        || lower.contains("path not found")
        || lower.contains("not found")
    {
        return "missing_file";
    }
    if lower.contains("invalid argument")
        || lower.contains("invalid param")
        || lower.contains("missing required")
        || lower.contains("schema validation")
        || lower.contains("unknown field")
        || lower.contains("cannot parse")
        || lower.contains("illegal option")
        || lower.contains("invalid option")
        || lower.contains("unrecognized option")
        || lower.contains("invalid json")
        || lower.contains("expected string")
        || lower.contains("expected object")
        || lower.contains("bad request")
    {
        return "invalid_arguments";
    }
    if lower.contains("exit code")
        || lower.contains("exit status")
        || lower.contains("exited with")
        || lower.contains("non-zero")
        || lower.contains("command failed")
        || lower.contains("compilation failed")
        || lower.contains("test failed")
        || lower.contains("error[e")
        || tool_name == "shell"
    {
        return "command_exit_nonzero";
    }
    "other"
}

/// Pair failing tool calls with causally related later succeeding calls.
///
/// Returns `(attributed_recoveries, unrecovered_failure_indices)`.
pub(super) fn analyze_causal_recoveries(traces: &[ToolTurnTrace]) -> (Vec<AttributedRecovery>, Vec<usize>) {
    let mut unrecovered: Vec<usize> = Vec::new();
    let mut recoveries: Vec<AttributedRecovery> = Vec::new();

    for (idx, trace) in traces.iter().enumerate() {
        if !trace.succeeded {
            unrecovered.push(idx);
            continue;
        }
        let matched = unrecovered.iter().rposition(|&fail_idx| {
            traces
                .get(fail_idx)
                .is_some_and(|fail| matches!(match_causal_recovery(fail, trace), CausalMatch::Matched(_)))
        });
        if let Some(pos) = matched
            && let Some(&fail_idx) = unrecovered.get(pos)
            && let Some(fail) = traces.get(fail_idx)
            && let CausalMatch::Matched(param_diff) = match_causal_recovery(fail, trace)
        {
            let error_class = fail.error_class.clone().unwrap_or_else(|| "other".to_owned());
            let recovery_evidence = match trace.redacted_output_summary.as_deref() {
                Some(out) if !out.is_empty() => format!("{} succeeded: {out}", trace.tool_name),
                _ => format!("{} succeeded after {error_class}", trace.tool_name),
            };
            recoveries.push(AttributedRecovery {
                failing_tool: fail.tool_name.clone(),
                recovery_tool: trace.tool_name.clone(),
                error_class: error_class.clone(),
                effective_param_diff: param_diff,
                recovery_evidence,
            });
            let resolved_tool = fail.tool_name.as_str();
            unrecovered.retain(|&pending_idx| {
                traces.get(pending_idx).is_some_and(|pending| {
                    pending_idx != fail_idx
                        && !(pending.tool_name == resolved_tool
                            && pending.error_class.as_deref().unwrap_or("other") == error_class)
                })
            });
        }
    }

    (recoveries, unrecovered)
}

enum CausalMatch {
    Matched(Option<String>),
    NotRelated,
}

/// Check if `succ` is a genuine causal recovery for `fail`.
///
/// Returns [`CausalMatch::Matched`] on causal recovery, or [`CausalMatch::NotRelated`] when
/// unrelated or when the same tool was retried with identical captured parameters.
fn match_causal_recovery(fail: &ToolTurnTrace, succ: &ToolTurnTrace) -> CausalMatch {
    if fail.succeeded || !succ.succeeded {
        return CausalMatch::NotRelated;
    }

    if fail.tool_name == succ.tool_name {
        let has_params = !fail.redacted_input_params.is_empty() || !succ.redacted_input_params.is_empty();
        if has_params {
            return compute_param_diff(&fail.redacted_input_params, &succ.redacted_input_params)
                .map_or(CausalMatch::NotRelated, |diff| CausalMatch::Matched(Some(diff)));
        }
        return CausalMatch::Matched(None);
    }

    let error_class = fail.error_class.as_deref().unwrap_or("other");
    if !is_known_paired_recovery(&fail.tool_name, &succ.tool_name, error_class) {
        return CausalMatch::NotRelated;
    }
    if !targets_compatible(&fail.redacted_input_params, &succ.redacted_input_params) {
        return CausalMatch::NotRelated;
    }

    let diff = compute_paired_tool_diff(
        &fail.tool_name,
        &fail.redacted_input_params,
        &succ.tool_name,
        &succ.redacted_input_params,
    );
    CausalMatch::Matched(Some(diff))
}

fn is_known_paired_recovery(fail_tool: &str, succ_tool: &str, error_class: &str) -> bool {
    match (fail_tool, succ_tool) {
        ("file_edit", "file_write" | "apply_patch" | "write_file")
        | ("file_write", "file_edit" | "apply_patch")
        | ("edit_file", "write_file" | "file_write")
        | ("write_file", "edit_file" | "file_edit")
        | ("http_request", "web_fetch")
        | ("web_fetch", "http_request") => true,
        ("file_read" | "read_file", "glob_search" | "file_search" | "find_files") => error_class == "missing_file",
        ("shell", "build_diagnostics") | ("build_diagnostics", "shell") => error_class == "command_exit_nonzero",
        _ => false,
    }
}

fn extract_target_hint(params: &BTreeMap<String, String>) -> Option<&str> {
    for key in TARGET_PARAM_KEYS {
        if let Some(val) = params.get(*key).map(String::as_str).filter(|v| !v.is_empty()) {
            return Some(val);
        }
    }
    None
}

fn targets_compatible(fail_params: &BTreeMap<String, String>, succ_params: &BTreeMap<String, String>) -> bool {
    let (Some(a), Some(b)) = (extract_target_hint(fail_params), extract_target_hint(succ_params)) else {
        return true;
    };
    if a == b {
        return true;
    }
    let norm_a = a.trim_start_matches("./");
    let norm_b = b.trim_start_matches("./");
    if norm_a == norm_b {
        return true;
    }
    // Check shared filename stem/basename or URL host.
    let base_a = norm_a.rsplit('/').next().unwrap_or(norm_a);
    let base_b = norm_b.rsplit('/').next().unwrap_or(norm_b);
    !base_a.is_empty() && base_a == base_b
}

fn compute_param_diff(
    fail_params: &BTreeMap<String, String>,
    succ_params: &BTreeMap<String, String>,
) -> Option<String> {
    let mut keys = BTreeSet::new();
    for k in fail_params.keys().chain(succ_params.keys()) {
        keys.insert(k.as_str());
    }
    let mut parts = Vec::new();
    for key in keys {
        match (fail_params.get(key), succ_params.get(key)) {
            (Some(old), Some(new)) if old != new => {
                parts.push(format!("{key}: '{old}' -> '{new}'"));
            }
            (None, Some(new)) => {
                parts.push(format!("+{key}='{new}'"));
            }
            (Some(old), None) => {
                parts.push(format!("-{key}='{old}'"));
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join(", ");
    Some(collapse_and_truncate(&joined, MAX_PARAM_DIFF_CHARS))
}

fn compute_paired_tool_diff(
    fail_tool: &str,
    fail_params: &BTreeMap<String, String>,
    succ_tool: &str,
    succ_params: &BTreeMap<String, String>,
) -> String {
    let base = format!("tool: {fail_tool} -> {succ_tool}");
    match compute_param_diff(fail_params, succ_params) {
        Some(param_diff) => collapse_and_truncate(&format!("{base}; {param_diff}"), MAX_PARAM_DIFF_CHARS),
        None => base,
    }
}

fn summarize_redacted_params(arguments: &serde_json::Value, had_redaction: &mut bool) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(map) = arguments.as_object() else {
        return out;
    };
    for (key, value) in map {
        let raw_val = match value {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let clean = if is_credential_key(key) {
            if !raw_val.is_empty() {
                *had_redaction = true;
            }
            REDACTED.to_owned()
        } else {
            let redacted = redact_secrets(&raw_val);
            if redacted != raw_val {
                *had_redaction = true;
            }
            collapse_and_truncate(&redacted, MAX_PARAM_VALUE_CHARS)
        };
        out.insert(key.clone(), clean);
    }
    out
}

fn parse_tool_arguments(raw: Option<&serde_json::Value>) -> serde_json::Value {
    match raw {
        Some(serde_json::Value::String(s)) => serde_json::from_str::<serde_json::Value>(s)
            .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new())),
        Some(serde_json::Value::Object(map)) => serde_json::Value::Object(map.clone()),
        _ => serde_json::Value::Object(serde_json::Map::new()),
    }
}

fn parse_prompt_tool_calls(text: &str) -> Vec<(String, serde_json::Value)> {
    let mut out = Vec::new();
    for segment in text.split("<tool_call>").skip(1) {
        let Some((body, _)) = segment.split_once("</tool_call>") else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(body.trim()) else {
            continue;
        };
        let name = val.get("name").and_then(serde_json::Value::as_str).unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }
        let args = parse_tool_arguments(val.get("arguments").or_else(|| val.get("parameters")));
        out.push((name.to_owned(), args));
    }
    out
}

fn parse_prompt_tool_results(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for segment in text.split("<tool_result name=\"").skip(1) {
        let Some((tool_name, rest)) = segment.split_once("\">") else {
            continue;
        };
        let Some((body, _)) = rest.split_once("</tool_result>") else {
            continue;
        };
        let name = tool_name.trim();
        if !name.is_empty() {
            out.push((name.to_owned(), body.trim().to_owned()));
        }
    }
    out
}

fn take_matching_prompt_args(pending: &mut Vec<(String, serde_json::Value)>, tool_name: &str) -> serde_json::Value {
    if let Some(pos) = pending.iter().position(|(name, _)| name == tool_name) {
        return pending.remove(pos).1;
    }
    serde_json::Value::Object(serde_json::Map::new())
}

fn infer_call_succeeded(
    tool_name: &str,
    args: &serde_json::Value,
    content: &str,
    remaining_failures: &mut Vec<(String, String)>,
    remaining_shells: &mut Vec<(String, bool)>,
) -> bool {
    if tool_name == "shell"
        && let Some(cmd) = args
            .get("command")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty())
        && let Some(pos) = remaining_shells.iter().position(|(recorded, _)| recorded == cmd)
    {
        let (_, ok) = remaining_shells.remove(pos);
        if !ok && let Some(f_pos) = remaining_failures.iter().position(|(t, _)| t == tool_name) {
            remaining_failures.remove(f_pos);
        }
        return ok;
    }

    let normalized_content = collapse_and_truncate(&redact_secrets(content), MAX_OUTPUT_SUMMARY_CHARS);
    if let Some(pos) = remaining_failures.iter().position(|(failed_tool, snippet)| {
        failed_tool == tool_name
            && (!snippet.is_empty()
                && (normalized_content.contains(snippet.as_str()) || snippet.contains(normalized_content.as_str())))
    }) {
        remaining_failures.remove(pos);
        return false;
    }

    if looks_like_tool_failure(content) {
        if let Some(pos) = remaining_failures.iter().position(|(t, _)| t == tool_name) {
            remaining_failures.remove(pos);
        }
        return false;
    }

    true
}

fn looks_like_tool_failure(content: &str) -> bool {
    let trimmed = content.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("error:")
        || lower.starts_with("error ")
        || lower.starts_with("failed:")
        || lower.contains("exit status:")
        || lower.contains("exit code:")
        || lower.contains("exited with status")
        || lower.contains("permission denied")
        || lower.contains("no such file or directory")
        || lower.contains("target not found")
        || lower.contains("timed out")
        || lower.contains("illegal option")
        || lower.contains("invalid argument")
}

fn max_single_tool_failures_traces(traces: &[&ToolTurnTrace]) -> usize {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut max_count = 0usize;
    for trace in traces {
        let count = counts.entry(trace.tool_name.as_str()).or_insert(0);
        *count = count.saturating_add(1);
        if *count > max_count {
            max_count = *count;
        }
    }
    max_count
}

fn collect_unique_tools_from_traces(traces: &[&ToolTurnTrace]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    for trace in traces {
        if seen.insert(trace.tool_name.as_str()) {
            ordered.push(trace.tool_name.clone());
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

fn build_failure_trace_from_traces(traces: &[&ToolTurnTrace], pre_redacted: &mut bool) -> String {
    let joined = traces
        .iter()
        .map(|trace| {
            let cls = trace.error_class.as_deref().unwrap_or("other");
            match trace.redacted_output_summary.as_deref() {
                Some(summary) if !summary.is_empty() => format!("{} [{}]: {summary}", trace.tool_name, cls),
                _ => format!("{} [{}]", trace.tool_name, cls),
            }
        })
        .collect::<Vec<_>>()
        .join("; ");
    redact_collapse_and_truncate(&joined, MAX_FAILURE_TRACE_CHARS, pre_redacted)
}

fn build_attributed_resolution_guidance(recovery: &AttributedRecovery, pre_redacted: &mut bool) -> String {
    let raw = match recovery.effective_param_diff.as_deref() {
        Some(diff) if !diff.is_empty() => format!(
            "For {} ({}), recover via {} with adjusted parameters [{}]; evidence: {}",
            recovery.failing_tool, recovery.error_class, recovery.recovery_tool, diff, recovery.recovery_evidence
        ),
        _ => format!(
            "For {} ({}), recovered via {}; evidence: {}",
            recovery.failing_tool, recovery.error_class, recovery.recovery_tool, recovery.recovery_evidence
        ),
    };
    redact_collapse_and_truncate(&raw, MAX_RESOLUTION_CHARS, pre_redacted)
}

fn redact_collapse_and_truncate(raw: &str, max_chars: usize, pre_redacted: &mut bool) -> String {
    let redacted = redact_secrets(raw);
    if redacted != raw {
        *pre_redacted = true;
    }
    collapse_and_truncate(&redacted, max_chars)
}

fn collapse_and_truncate(text: &str, max_chars: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

fn compute_turn_evidence_hash(
    turn_start: usize,
    user_message: &str,
    traces: &[ToolTurnTrace],
    assistant_tail_len: usize,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"prx-turn-distill-ev-v1\0");
    hasher.update((turn_start as u64).to_le_bytes());
    hasher.update(redact_secrets(user_message).as_bytes());
    hasher.update(b"\0");
    hasher.update((assistant_tail_len as u64).to_le_bytes());
    for trace in traces {
        hasher.update(b"\x1e");
        hasher.update(trace.tool_name.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(if trace.succeeded { b"1" } else { b"0" });
        if let Some(ref cls) = trace.error_class {
            hasher.update(cls.as_bytes());
        }
        for (k, v) in &trace.redacted_input_params {
            hasher.update(b"\x1d");
            hasher.update(k.as_bytes());
            hasher.update(b"=");
            hasher.update(v.as_bytes());
        }
        if let Some(ref summary) = trace.redacted_output_summary {
            hasher.update(b"\x1c");
            hasher.update(summary.as_bytes());
        }
    }
    let digest = hex::encode(hasher.finalize());
    let prefix: String = digest.chars().take(24).collect();
    format!("tev-{prefix}")
}

fn distill_dedup_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir
        .join("self")
        .join("evolve")
        .join("distill_evidence_hashes.json")
}

fn has_recorded_distill_evidence(workspace_dir: &Path, evidence_hash: &str) -> bool {
    let path = distill_dedup_path(workspace_dir);
    let Ok(raw) = fs::read_to_string(&path) else {
        return false;
    };
    let Ok(store) = serde_json::from_str::<DistillEvidenceDedupStore>(&raw) else {
        return false;
    };
    store.evidence_hashes.iter().any(|existing| existing == evidence_hash)
}

fn mark_distill_evidence_recorded(workspace_dir: &Path, evidence_hash: &str) -> anyhow::Result<()> {
    let path = distill_dedup_path(workspace_dir);
    let mut store = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<DistillEvidenceDedupStore>(&raw).ok())
        .unwrap_or(DistillEvidenceDedupStore {
            schema_version: 1,
            evidence_hashes: Vec::new(),
        });
    if store.evidence_hashes.iter().any(|existing| existing == evidence_hash) {
        return Ok(());
    }
    if store.evidence_hashes.len() >= MAX_RECORDED_EVIDENCE_HASHES {
        store.evidence_hashes.remove(0);
    }
    store.evidence_hashes.push(evidence_hash.to_owned());

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(PRIVATE_DIR_MODE))?;
        }
    }
    let bytes = serde_json::to_vec_pretty(&store)?;
    let tmp_path = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut file = fs::File::create(&tmp_path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))?;
    }
    file.write_all(&bytes)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    fs::rename(&tmp_path, &path)?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::agent::turn_context::RequestToolSurfaceCache;
    use crate::self_system::evolution::lessons::{lessons_store_path, list_lessons, render_lesson_context};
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
        assert_eq!(lessons[0].error_class.as_deref(), Some("permission_or_sandbox"));
        assert!(lessons[0].recovery_evidence.is_some());
        assert!(
            !lessons[0]
                .guidance
                .contains("inspect the error and recover with adjusted inputs via"),
            "must not emit old generic template sentence"
        );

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

    #[test]
    fn prx06_adjusted_param_recovery_writes_structured_redacted_lesson_and_dedups_by_evidence_hash() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let secret = "sk-live-prx06secretvalue999999";
        let traces = vec![
            ToolTurnTrace::from_raw(
                "file_edit",
                &serde_json::json!({
                    "path": "src/parser.rs",
                    "old_text": "fn parse()",
                    "api_token": secret
                }),
                false,
                &format!("Error: edit_target_mismatch old_text not found while using {secret}"),
            ),
            ToolTurnTrace::from_raw(
                "file_edit",
                &serde_json::json!({
                    "path": "src/parser.rs",
                    "old_text": "pub fn parse()",
                    "api_token": secret
                }),
                true,
                "applied cleanly to src/parser.rs (1 hunk)",
            ),
        ];

        let first = distill_turn_with_traces(
            dir.path(),
            &StructuredTurnDistillInput {
                user_message: "fix parser visibility",
                traces: &traces,
                injected_lesson_ids: &[],
                evidence_hash: Some("ev-turn-001"),
                pre_redacted: false,
            },
        )
        .expect("test: adjusted-parameter recovery must distill");
        assert!(first.redacted);
        assert!(first.lesson_id.is_some());
        assert!(first.negative_id.is_some());

        // (d) Duplicate report with identical evidence_hash must NOT double-count.
        let dup = distill_turn_with_traces(
            dir.path(),
            &StructuredTurnDistillInput {
                user_message: "fix parser visibility",
                traces: &traces,
                injected_lesson_ids: &[],
                evidence_hash: Some("ev-turn-001"),
                pre_redacted: false,
            },
        );
        assert!(dup.is_none(), "duplicate evidence_hash must be skipped idempotently");

        let lessons = list_lessons(dir.path(), Some("coding"), false, 10).expect("test: list lessons");
        assert_eq!(lessons.len(), 1);
        let lesson = &lessons[0];
        assert_eq!(lesson.error_class.as_deref(), Some("edit_target_mismatch"));
        let diff = lesson
            .param_diff_summary
            .as_deref()
            .expect("param_diff_summary must be recorded");
        assert!(
            diff.contains("old_text: 'fn parse()' -> 'pub fn parse()'"),
            "diff={diff}"
        );
        assert!(!diff.contains(secret));
        let evidence = lesson
            .recovery_evidence
            .as_deref()
            .expect("recovery_evidence must be recorded");
        assert!(
            evidence.contains("file_edit succeeded: applied cleanly to src/parser.rs"),
            "evidence={evidence}"
        );

        let negatives = list_negative_results(dir.path(), None, None, 10).expect("test: list negatives");
        assert_eq!(negatives.len(), 1);
        assert_eq!(
            negatives[0].attempts_count, 1,
            "duplicate report with same evidence_hash must not double-count attempts"
        );

        let raw_lessons = fs::read_to_string(lessons_store_path(dir.path())).expect("read lessons.json");
        assert!(!raw_lessons.contains(secret));
    }

    #[test]
    fn prx06_unrelated_tool_success_after_failure_is_not_recorded_as_recovery() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let traces = vec![
            ToolTurnTrace::from_raw(
                "file_edit",
                &serde_json::json!({"path": "src/lib.rs", "old_text": "foo"}),
                false,
                "Error: target not found",
            ),
            ToolTurnTrace::from_raw(
                "memory_store",
                &serde_json::json!({"key": "note", "value": "remembered"}),
                true,
                "stored",
            ),
        ];

        // Single failure + unrelated tool success -> no recovery, no lesson, no negative noise.
        let report = distill_turn_with_traces(
            dir.path(),
            &StructuredTurnDistillInput {
                user_message: "update src/lib.rs",
                traces: &traces,
                injected_lesson_ids: &[],
                evidence_hash: Some("ev-unrelated-1"),
                pre_redacted: false,
            },
        );
        assert!(
            report.is_none(),
            "unrelated memory_store success must NOT count as recovery for file_edit failure"
        );
        assert!(!lessons_store_path(dir.path()).exists());

        // Repeated failures + unrelated tool success -> negative ledger ONLY, zero positive lesson.
        let repeated_traces = vec![
            traces[0].clone(),
            ToolTurnTrace::from_raw(
                "file_edit",
                &serde_json::json!({"path": "src/lib.rs", "old_text": "foo2"}),
                false,
                "Error: target not found",
            ),
            traces[1].clone(),
        ];
        let repeated_report = distill_turn_with_traces(
            dir.path(),
            &StructuredTurnDistillInput {
                user_message: "update src/lib.rs",
                traces: &repeated_traces,
                injected_lesson_ids: &[],
                evidence_hash: Some("ev-unrelated-2"),
                pre_redacted: false,
            },
        )
        .expect("repeated unrecovered failures must record negative entry");
        assert!(repeated_report.negative_id.is_some());
        assert!(
            repeated_report.lesson_id.is_none(),
            "unrelated tool success must never produce a positive lesson"
        );
        assert!(!lessons_store_path(dir.path()).exists());

        // Paired recovery tool acting on a DIFFERENT file target is also rejected.
        let mismatched_target = vec![
            traces[0].clone(),
            ToolTurnTrace::from_raw(
                "file_write",
                &serde_json::json!({"path": "docs/other.md", "content": "unrelated"}),
                true,
                "wrote docs/other.md",
            ),
        ];
        assert!(
            analyze_causal_recoveries(&mismatched_target).0.is_empty(),
            "paired tool on different file target must not count as recovery"
        );

        // Paired recovery tool acting on the SAME file target IS a valid recovery.
        let paired_same_target = vec![
            traces[0].clone(),
            ToolTurnTrace::from_raw(
                "file_write",
                &serde_json::json!({"path": "src/lib.rs", "content": "pub fn fixed() {}"}),
                true,
                "wrote src/lib.rs",
            ),
        ];
        let (paired_recs, unrec) = analyze_causal_recoveries(&paired_same_target);
        assert_eq!(paired_recs.len(), 1);
        assert_eq!(unrec, Vec::<usize>::new());
        assert_eq!(paired_recs[0].failing_tool, "file_edit");
        assert_eq!(paired_recs[0].recovery_tool, "file_write");
    }

    #[test]
    fn prx06_history_extraction_and_injected_vs_disabled_lesson_attribution() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let mut setup_state = fresh_turn_state();
        setup_state.record_tool_outcome("file_edit", false, "Error: old_text mismatch");
        setup_state.record_tool_outcome("file_edit", true, "applied cleanly");
        let distilled = maybe_distill_turn_outcome(dir.path(), "refactor handler", &setup_state).expect("seed lesson");
        let lesson_id = distilled.lesson_id.expect("lesson id");

        let lesson_block = render_lesson_context(dir.path(), &["coding"], 5, 2048)
            .expect("render")
            .expect("lesson block");

        // Turn WITH lesson injected in system prompt: clean tool turn attributes success once.
        let injected_history = vec![
            ChatMessage::system(format!("Base system prompt.\n\n{lesson_block}")),
            ChatMessage::user("refactor another handler"),
            ChatMessage::assistant(
                serde_json::json!({
                    "content": null,
                    "tool_calls": [{"id": "tc-1", "name": "file_edit", "arguments": "{\"path\":\"src/h.rs\",\"old_text\":\"a\",\"new_text\":\"b\"}"}]
                })
                .to_string(),
            ),
            ChatMessage::tool(
                serde_json::json!({"tool_call_id": "tc-1", "content": "applied cleanly"}).to_string(),
            ),
            ChatMessage::assistant("Done."),
        ];
        let clean_state = fresh_turn_state();
        let _ =
            maybe_distill_turn_from_history(dir.path(), "refactor another handler", &clean_state, &injected_history);
        // Re-running on identical turn history is idempotent (no double-count).
        let _ =
            maybe_distill_turn_from_history(dir.path(), "refactor another handler", &clean_state, &injected_history);

        let after_injected = list_lessons(dir.path(), Some("coding"), false, 10).expect("list");
        assert_eq!(after_injected[0].lesson_id, lesson_id);
        assert_eq!(after_injected[0].attributed_successes, 1);
        assert_eq!(after_injected[0].attributed_failures, 0);

        // Turn WITH lesson injection disabled (no lesson block in system prompt): counters unchanged!
        let disabled_history = vec![
            ChatMessage::system("Base system prompt without lessons."),
            ChatMessage::user("refactor third handler"),
            ChatMessage::assistant(
                serde_json::json!({
                    "content": null,
                    "tool_calls": [{"id": "tc-2", "name": "file_edit", "arguments": "{\"path\":\"src/h2.rs\"}"}]
                })
                .to_string(),
            ),
            ChatMessage::tool(serde_json::json!({"tool_call_id": "tc-2", "content": "applied cleanly"}).to_string()),
            ChatMessage::assistant("Done."),
        ];
        assert_eq!(
            extract_injected_lesson_ids_from_history(&disabled_history),
            Vec::<String>::new()
        );
        let _ = maybe_distill_turn_from_history(dir.path(), "refactor third handler", &clean_state, &disabled_history);

        let after_disabled = list_lessons(dir.path(), Some("coding"), false, 10).expect("list");
        assert_eq!(
            after_disabled[0].attributed_successes, 1,
            "injection-disabled turn must not increment attributed lesson counters"
        );
    }
}
