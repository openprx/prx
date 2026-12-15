//! Hands-Free Evolution Autopilot Tick.
//!
//! Coordinates three closed-loop self-evolution checks in a single bounded tick:
//! 1. Scans the workspace Negative-Result Ledger for recurring failure patterns
//!    (`attempts_count >= threshold`).
//! 2. Discovers and executes the holdout benchmark suite (`req.suite_path` or
//!    `<workspace>/self/evolution/benchmarks/default_suite.json`) against the
//!    explicit or latest persisted baseline report.
//! 3. When `use_model` is enabled and a valid Git repository is provided, runs a
//!    bounded (`1..=3` rounds) S8 isolated-worktree sandbox loop targeting
//!    regressed benchmark cases or the top recurring failure — never touching
//!    the live repository.
//!
//! Persists the latest report atomically to
//! `<workspace>/self/evolution/autopilot_last.json` (`0600`) and appends a
//! compact JSONL summary to `<workspace>/self/evolution/autopilot_history.jsonl`
//! (`0600`).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::auto_distill::{
    BenchmarkBaselineSnapshot, BenchmarkCase, BenchmarkGateReport, BenchmarkSuiteManifest, benchmark_case_digest,
    benchmark_suite_digest, benchmarks_dir, load_baseline_results, load_benchmark_suite, run_benchmark_gate,
};
use super::negative_ledger::list_negative_results;
use super::s8_sandbox_loop::{S8SandboxLoopReport, S8SandboxLoopRequest, S8VerificationMode, run_s8_sandbox_loop};
use crate::config::Config;
use crate::security::redaction::redact_secrets;

#[path = "autopilot_strategy.rs"]
mod strategy;

pub use strategy::{
    LoadedStrategy, RepairStrategyConfig, StrategyApprovalRecord, StrategyAuditEvent, StrategyGenerationRecord,
    StrategyLoadReceipt, StrategyPilotComponent, StrategyRollbackOutcome, StrategyStatusSnapshot,
    StrategyVersionRegistry, StrategyVersionStatus, StrategyVersionSummary, activate_strategy_version,
    approve_strategy_version, load_active_strategy_with_receipt, read_strategy_load_receipt, read_strategy_registry,
    rollback_strategy_version, stage_strategy_version, strategy_load_receipt_path, strategy_status_snapshot,
    strategy_versions_path,
};

const MAX_RECURRING_FAILURES: usize = 5;
const MAX_SUMMARY_CHARS: usize = 240;
const MIN_RECURRING_THRESHOLD: u32 = 2;
const DEFAULT_MAX_S8_ROUNDS: usize = 3;
const MIN_S8_ROUNDS: usize = 1;
const MAX_S8_ROUNDS: usize = 3;

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Configuration for a single hands-free evolution autopilot tick.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutopilotTickRequest {
    pub repo_root: Option<PathBuf>,
    pub suite_path: Option<PathBuf>,
    pub baseline_report_path: Option<PathBuf>,
    pub max_s8_rounds: usize,
    pub use_model: bool,
    pub recurring_failure_threshold: u32,
    #[serde(default)]
    pub auto_rollback_strategy_on_regression: bool,
}

impl Default for AutopilotTickRequest {
    fn default() -> Self {
        Self {
            repo_root: None,
            suite_path: None,
            baseline_report_path: None,
            max_s8_rounds: DEFAULT_MAX_S8_ROUNDS,
            use_model: false,
            recurring_failure_threshold: MIN_RECURRING_THRESHOLD,
            auto_rollback_strategy_on_regression: false,
        }
    }
}

/// Persisted report produced by [`run_autopilot_tick`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AutopilotTickReport {
    pub tick_id: String,
    pub timestamp: String,
    pub status: String,
    pub recurring_failures: Vec<String>,
    pub benchmark_report: Option<BenchmarkGateReport>,
    pub s8_report: Option<S8SandboxLoopReport>,
    #[serde(default)]
    pub active_strategy_version: Option<String>,
    #[serde(default)]
    pub active_strategy_digest: Option<String>,
    pub notes: Vec<String>,
}

/// Path to the latest persisted autopilot tick report (`self/evolution/autopilot_last.json`).
#[must_use]
pub fn autopilot_last_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("evolution").join("autopilot_last.json")
}

/// Path to the append-only autopilot tick history log (`self/evolution/autopilot_history.jsonl`).
#[must_use]
pub fn autopilot_history_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir
        .join("self")
        .join("evolution")
        .join("autopilot_history.jsonl")
}

/// Execute one bounded hands-free evolution autopilot tick and persist its report.
pub async fn run_autopilot_tick(
    config: &Config,
    workspace_dir: &Path,
    req: &AutopilotTickRequest,
) -> Result<AutopilotTickReport> {
    let tick_id = format!("ap-{}", Uuid::new_v4().simple());
    let timestamp = Utc::now().to_rfc3339();
    let mut notes = Vec::new();

    // 0. Load active repair-strategy selector generation and persist its load receipt
    //    (read-only on any live git repository).
    let loaded_strategy = load_active_strategy_with_receipt(workspace_dir, &tick_id)?;
    let (mut active_strategy_version, mut active_strategy_digest, active_strategy_rules) =
        if loaded_strategy.receipt.enabled {
            (
                Some(loaded_strategy.receipt.loaded_version_id.clone()),
                Some(loaded_strategy.receipt.strategy_digest_sha256.clone()),
                loaded_strategy.rules,
            )
        } else {
            notes.push("strategy selector is disabled; running without strategy overrides".to_string());
            (None, None, None)
        };

    // 1. Scan Negative-Result Ledger for recurring failure patterns.
    let threshold = u64::from(req.recurring_failure_threshold.max(MIN_RECURRING_THRESHOLD));
    let recurring_failures = collect_recurring_failures(workspace_dir, threshold)?;
    if let (Some(rules), Some(version_id)) = (active_strategy_rules.as_ref(), active_strategy_version.as_deref())
        && !recurring_failures.is_empty()
    {
        let categories: Vec<String> = recurring_failures
            .iter()
            .map(|summary| rules.classify_failure(summary))
            .collect();
        let focus = rules.rank_repair_focus(&categories);
        let top_hint = rules.diagnostic_hints().first().map_or("none", String::as_str);
        notes.push(format!(
            "strategy `{version_id}` classified {} recurring failure(s); repair focus=[{}], top_hint={top_hint}",
            recurring_failures.len(),
            focus.join(", ")
        ));
    }

    // 2. Resolve holdout benchmark suite and run quantitative gate if configured.
    let resolved_suite_path = resolve_suite_path(workspace_dir, req.suite_path.as_deref());
    let optional_holdout_suite = load_optional_holdout_suite(workspace_dir);
    let benchmark_outcome = if let Some(ref suite_path) = resolved_suite_path {
        let suite = load_benchmark_suite(suite_path)?;
        let baseline = if let Some(ref base_path) = req.baseline_report_path {
            Some(load_baseline_results(base_path)?)
        } else {
            find_latest_baseline_results(workspace_dir, &suite)
        };
        let gate_report = run_benchmark_gate(workspace_dir, &suite, baseline.as_ref())?;
        Some((suite, gate_report))
    } else {
        None
    };

    // 3. Decide action cleanly.
    let clamped_rounds = if req.max_s8_rounds == 0 {
        DEFAULT_MAX_S8_ROUNDS
    } else {
        req.max_s8_rounds.clamp(MIN_S8_ROUNDS, MAX_S8_ROUNDS)
    };
    let valid_repo = req.repo_root.as_deref().filter(|path| is_valid_git_repo(path));
    let mut s8_report: Option<S8SandboxLoopReport> = None;

    let status = if let Some((ref suite, ref bench)) = benchmark_outcome
        && !bench.gate_passed
    {
        let mut status = "regression_detected".to_string();
        let failed_ids = failing_case_ids(suite, bench);
        notes.push(format!(
            "benchmark suite `{}` failed gate ({}/{} passed; baseline_status={}; classification={}; failing: {})",
            bench.suite_id,
            bench.candidate_passed,
            bench.total_cases,
            bench.baseline_status,
            bench.outcome_classification,
            if failed_ids.is_empty() {
                "none".to_string()
            } else {
                failed_ids.join(", ")
            }
        ));

        if active_strategy_version.as_deref().is_some_and(|v| v != "G0") {
            if req.auto_rollback_strategy_on_regression {
                match maybe_rollback_strategy_on_regression(workspace_dir, bench, &tick_id) {
                    Ok(Some(outcome)) => {
                        active_strategy_version = outcome.restored_version_id.clone();
                        active_strategy_digest =
                            outcome.enabled.then(|| outcome.receipt.strategy_digest_sha256.clone());
                        notes.push(format!(
                            "auto-rolled back strategy `{}` -> `{}` after benchmark regression in suite `{}`",
                            outcome.rolled_back_version_id,
                            outcome.restored_version_id.as_deref().unwrap_or("disabled"),
                            bench.suite_id
                        ));
                        status = "regression_rolled_back".to_string();
                    }
                    Ok(None) => {}
                    Err(err) => {
                        notes.push(format!(
                            "strategy auto-rollback failed: {}",
                            truncate_clean(&redact_secrets(&format!("{err:#}")), MAX_SUMMARY_CHARS)
                        ));
                    }
                }
            } else if let Some(ref version_id) = active_strategy_version {
                notes.push(format!(
                    "non-baseline strategy `{version_id}` active during benchmark regression; run `prx evolution strategy-rollback` or tick with `--auto-rollback-strategy` to restore previous version"
                ));
            }
        }

        if bench.outcome_classification == "invalid_suite" {
            notes.push("invalid benchmark suite rejected; skipping S8".to_string());
        } else if failed_ids.is_empty()
            && matches!(
                bench.baseline_status.as_str(),
                "mismatched_requires_parent_rerun" | "legacy_array_rejected"
            )
        {
            notes.push(format!(
                "baseline rejected ({}); parent re-evaluation required before S8 promotion",
                bench.baseline_status
            ));
        } else if req.use_model
            && let Some(repo_root) = valid_repo
        {
            let s8_req = build_regression_s8_request(
                repo_root,
                suite,
                optional_holdout_suite.as_ref(),
                bench,
                &failed_ids,
                clamped_rounds,
            );
            let mut loop_cfg = config.clone();
            loop_cfg.workspace_dir = workspace_dir.to_path_buf();
            match run_s8_sandbox_loop(&loop_cfg, &s8_req).await {
                Ok(report) => {
                    let promotable = report.verification_evidence.as_ref().is_some_and(|ev| ev.promotable);
                    if promotable {
                        status = "proposal_promotable".to_string();
                        notes.push(format!(
                            "S8 sandbox loop passed full regression and holdout in {} round(s); promotable proposal {:?}",
                            report.rounds_used, report.proposal_id
                        ));
                    } else if report.proposal_id.is_some() {
                        status = "proposal_draft_staged".to_string();
                        let reasons = report
                            .verification_evidence
                            .as_ref()
                            .map(|ev| ev.promotion_block_reasons.join(", "))
                            .unwrap_or_default();
                        notes.push(format!(
                            "S8 sandbox loop staged non-promotable draft in {} round(s); proposal {:?} (blocked: {})",
                            report.rounds_used, report.proposal_id, reasons
                        ));
                    } else {
                        notes.push(format!(
                            "S8 sandbox loop did not verify within {} round(s)",
                            report.rounds_used
                        ));
                    }
                    s8_report = Some(report);
                }
                Err(err) => {
                    notes.push(format!(
                        "S8 sandbox loop skipped after error: {}",
                        truncate_clean(&redact_secrets(&format!("{err:#}")), MAX_SUMMARY_CHARS)
                    ));
                }
            }
        }
        status
    } else if !recurring_failures.is_empty()
        && req.use_model
        && let Some(repo_root) = valid_repo
    {
        let top_failure = recurring_failures.first().map_or("", String::as_str);
        let verify_cmd = if repo_root.join("Cargo.toml").is_file() {
            "cargo check --locked --all-targets".to_string()
        } else {
            "git diff --check".to_string()
        };
        let s8_req = S8SandboxLoopRequest {
            repo_root: repo_root.to_path_buf(),
            title: "Autopilot fix for recurring failure".to_string(),
            goal: format!("Address recurring failure observed in workspace ledger: {top_failure}"),
            verify_cmd,
            max_rounds: clamped_rounds,
            candidate_diffs: Vec::new(),
            use_model: true,
            verification_mode: S8VerificationMode::FastCheck,
            ..S8SandboxLoopRequest::default()
        };
        let mut loop_cfg = config.clone();
        loop_cfg.workspace_dir = workspace_dir.to_path_buf();
        match run_s8_sandbox_loop(&loop_cfg, &s8_req).await {
            Ok(report) => {
                let promotable = report.verification_evidence.as_ref().is_some_and(|ev| ev.promotable);
                let next_status = if promotable {
                    notes.push(format!(
                        "S8 sandbox loop passed full verification in {} round(s); promotable proposal {:?}",
                        report.rounds_used, report.proposal_id
                    ));
                    "proposal_promotable".to_string()
                } else if report.proposal_id.is_some() {
                    notes.push(format!(
                        "S8 sandbox loop staged fast-check draft in {} round(s); proposal {:?} (not promotable)",
                        report.rounds_used, report.proposal_id
                    ));
                    "proposal_draft_staged".to_string()
                } else {
                    notes.push(format!(
                        "S8 sandbox loop did not verify within {} round(s)",
                        report.rounds_used
                    ));
                    "recurring_failures_observed".to_string()
                };
                s8_report = Some(report);
                next_status
            }
            Err(err) => {
                notes.push(format!(
                    "S8 sandbox loop skipped after error: {}",
                    truncate_clean(&redact_secrets(&format!("{err:#}")), MAX_SUMMARY_CHARS)
                ));
                "recurring_failures_observed".to_string()
            }
        }
    } else if benchmark_outcome.as_ref().is_some_and(|(_, bench)| bench.gate_passed) {
        "benchmark_passed".to_string()
    } else if !recurring_failures.is_empty() {
        notes.push(format!(
            "observed {} recurring failure pattern(s) above threshold {}",
            recurring_failures.len(),
            threshold
        ));
        "recurring_failures_observed".to_string()
    } else {
        "idle".to_string()
    };

    let report = AutopilotTickReport {
        tick_id,
        timestamp,
        status,
        recurring_failures,
        benchmark_report: benchmark_outcome.map(|(_, bench)| bench),
        s8_report,
        active_strategy_version,
        active_strategy_digest,
        notes,
    };

    // 4. Persist report atomically and append JSONL history entry.
    persist_autopilot_report(workspace_dir, &report)?;
    Ok(report)
}

/// Opt-in helper that rolls back a non-`G0` active strategy generation when a
/// benchmark gate fails (`bench.gate_passed == false`).
pub fn maybe_rollback_strategy_on_regression(
    workspace_dir: &Path,
    bench: &BenchmarkGateReport,
    run_id: &str,
) -> Result<Option<StrategyRollbackOutcome>> {
    if bench.gate_passed {
        return Ok(None);
    }
    let Some(registry) = read_strategy_registry(workspace_dir)? else {
        return Ok(None);
    };
    let Some(active_id) = registry.active_version_id.as_deref() else {
        return Ok(None);
    };
    if !registry.enabled || active_id == "G0" {
        return Ok(None);
    }
    let reason = format!(
        "benchmark regression in suite `{}` ({}/{} passed; regressed: {})",
        bench.suite_id,
        bench.candidate_passed,
        bench.total_cases,
        if bench.regressed_cases.is_empty() {
            "none".to_string()
        } else {
            bench.regressed_cases.join(", ")
        }
    );
    rollback_strategy_version(workspace_dir, &reason, run_id).map(Some)
}

/// Wire workspace Negative-Result Ledger history into [`crate::research::planner::BudgetedResearchPlanner`]
/// so autonomous research planning automatically inherits recorded workspace failures without
/// altering ordinary agent autonomy or autopilot behavior.
pub fn plan_research_autopilot_round(
    workspace_dir: &Path,
    policy: crate::research::planner::PlannerPolicy,
    mut state: crate::research::planner::PlannerLoopState,
    candidates: &[crate::research::planner::PlannerCandidate],
) -> Result<crate::research::planner::PlannerDecision> {
    let entries = list_negative_results(workspace_dir, None, None, 200)?;
    for entry in entries {
        if entry.attempts_count > 0 {
            let key = entry.hypothesis.trim().to_owned();
            if key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                state
                    .failed_memory
                    .entry(key.clone())
                    .or_insert(crate::research::planner::PlannerFailureRecord {
                        param_digest: key,
                        operation: crate::research::planner::ResearchOperationKind::StageAPruneExperts,
                        reason: entry.reason,
                        failed_round: state.rounds_completed,
                    });
            }
        }
    }
    let planner = crate::research::planner::BudgetedResearchPlanner::new(policy);
    planner.plan_next_round(&state, candidates)
}

fn collect_recurring_failures(workspace_dir: &Path, threshold: u64) -> Result<Vec<String>> {
    let mut entries: Vec<_> = list_negative_results(workspace_dir, None, None, 200)?
        .into_iter()
        .filter(|entry| entry.attempts_count >= threshold)
        .collect();

    entries.sort_by(|a, b| {
        b.attempts_count
            .cmp(&a.attempts_count)
            .then_with(|| b.recorded_at.cmp(&a.recorded_at))
            .then_with(|| a.entry_id.cmp(&b.entry_id))
    });

    Ok(entries
        .into_iter()
        .take(MAX_RECURRING_FAILURES)
        .map(|entry| {
            let raw = format!(
                "[{} x{}] {} — {}: {}",
                entry.domain.as_str(),
                entry.attempts_count,
                entry.subject,
                entry.hypothesis,
                entry.reason
            );
            truncate_clean(&redact_secrets(&raw), MAX_SUMMARY_CHARS)
        })
        .collect())
}

fn resolve_suite_path(workspace_dir: &Path, explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    let default_suite = benchmarks_dir(workspace_dir).join("default_suite.json");
    default_suite.is_file().then_some(default_suite)
}

fn load_optional_holdout_suite(workspace_dir: &Path) -> Option<BenchmarkSuiteManifest> {
    let holdout_path = benchmarks_dir(workspace_dir).join("holdout_suite.json");
    if !holdout_path.is_file() {
        return None;
    }
    load_benchmark_suite(&holdout_path).ok()
}

fn find_latest_baseline_results(
    workspace_dir: &Path,
    suite: &BenchmarkSuiteManifest,
) -> Option<BenchmarkBaselineSnapshot> {
    let bench_root = benchmarks_dir(workspace_dir);
    if !bench_root.is_dir() {
        return None;
    }
    let expected_suite_digest = benchmark_suite_digest(suite);
    let expected_case_digests: BTreeMap<&str, String> = suite
        .cases
        .iter()
        .map(|case| (case.id.as_str(), benchmark_case_digest(case)))
        .collect();
    if expected_case_digests.is_empty() || expected_case_digests.len() != suite.cases.len() {
        return None;
    }

    let prefix = format!("{}-", sanitize_filename_stem(&suite.suite_id));
    let mut candidates: Vec<(String, PathBuf)> = fs::read_dir(&bench_root)
        .ok()?
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if !path.is_file() {
                return None;
            }
            let name = path.file_name()?.to_str()?.to_owned();
            if name.starts_with(&prefix) && name.ends_with(".json") {
                Some((name, path))
            } else {
                None
            }
        })
        .collect();

    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    // Pin automatic baselines strictly to previously accepted (`gate_passed == true`)
    // keyed reports whose suite_digest and per-case (case_id, case_digest) match exactly.
    // Never reuse legacy positional Vec<bool> arrays.
    for (_, path) in candidates {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(report) = serde_json::from_str::<BenchmarkGateReport>(&raw) else {
            continue;
        };
        if !report.gate_passed
            || report.case_outcomes.is_empty()
            || report.suite_digest != expected_suite_digest
            || report.case_outcomes.len() != expected_case_digests.len()
        {
            continue;
        }
        let all_match = expected_case_digests.iter().all(|(case_id, expected_digest)| {
            report
                .case_outcomes
                .get(*case_id)
                .is_some_and(|out| out.case_id == *case_id && out.case_digest == *expected_digest)
        });
        if all_match {
            return Some(report.to_baseline_snapshot());
        }
    }
    None
}

fn failing_case_ids(suite: &BenchmarkSuiteManifest, report: &BenchmarkGateReport) -> Vec<String> {
    let mut failed = Vec::new();
    for case in &suite.cases {
        let is_failed = report
            .case_outcomes
            .get(&case.id)
            .map(|outcome| !outcome.passed)
            .unwrap_or_else(|| report.regressed_cases.contains(&case.id));
        if is_failed && !failed.contains(&case.id) {
            failed.push(case.id.clone());
        }
    }
    for reg in &report.regressed_cases {
        if !failed.contains(reg) {
            failed.push(reg.clone());
        }
    }
    failed
}

fn build_regression_s8_request(
    repo_root: &Path,
    suite: &BenchmarkSuiteManifest,
    holdout_suite: Option<&BenchmarkSuiteManifest>,
    bench: &BenchmarkGateReport,
    failed_ids: &[String],
    max_rounds: usize,
) -> S8SandboxLoopRequest {
    let failure_cases: Vec<BenchmarkCase> = suite
        .cases
        .iter()
        .filter(|case| failed_ids.contains(&case.id))
        .cloned()
        .collect();
    let verify_cmd = failure_cases
        .first()
        .map(|case| case.command.clone())
        .unwrap_or_default();
    S8SandboxLoopRequest {
        repo_root: repo_root.to_path_buf(),
        title: format!("Autopilot regression fix for {}", bench.suite_id),
        goal: format!(
            "Fix holdout benchmark regression in suite `{}` for case(s): {}",
            bench.suite_id,
            failed_ids.join(", ")
        ),
        verify_cmd,
        max_rounds,
        candidate_diffs: Vec::new(),
        use_model: true,
        verification_mode: S8VerificationMode::SuiteVerification,
        failure_cases,
        suite_manifest: Some(suite.clone()),
        holdout_suite_manifest: holdout_suite.cloned(),
        suite_digest_sha256: Some(benchmark_suite_digest(suite)),
        artifact_path: None,
    }
}

fn is_valid_git_repo(path: &Path) -> bool {
    path.is_dir() && path.join(".git").exists()
}

fn sanitize_filename_stem(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "suite".to_string()
    } else {
        cleaned
    }
}

fn truncate_clean(raw: &str, max_chars: usize) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

fn persist_autopilot_report(workspace_dir: &Path, report: &AutopilotTickReport) -> Result<()> {
    let last_path = autopilot_last_path(workspace_dir);
    let history_path = autopilot_history_path(workspace_dir);
    if let Some(parent) = last_path.parent() {
        write_private_dir(parent)?;
    }

    let mut pretty = serde_json::to_vec_pretty(report).context("failed serializing autopilot_last.json")?;
    pretty.push(b'\n');
    write_private_file(&last_path, &pretty)?;

    let compact = serde_json::to_string(report).context("failed serializing autopilot_history.jsonl entry")?;
    append_private_jsonl(&history_path, &compact)?;
    Ok(())
}

fn write_private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("failed creating {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
            .with_context(|| format!("failed setting 0700 on {}", path.display()))?;
    }
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        write_private_dir(parent)?;
    }
    let tmp_path = path.with_extension(format!("tmp-{}", Uuid::new_v4().simple()));
    let mut file = fs::File::create(&tmp_path).with_context(|| format!("failed creating {}", tmp_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("failed setting 0600 on {}", tmp_path.display()))?;
    }
    file.write_all(bytes)
        .with_context(|| format!("failed writing {}", tmp_path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed syncing {}", tmp_path.display()))?;
    fs::rename(&tmp_path, path).with_context(|| {
        format!(
            "failed atomically replacing {} with {}",
            path.display(),
            tmp_path.display()
        )
    })
}

fn append_private_jsonl(path: &Path, line: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        write_private_dir(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(PRIVATE_FILE_MODE);
    }
    let mut file = opts
        .open(path)
        .with_context(|| format!("failed opening {} for append", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("failed setting 0600 on {}", path.display()))?;
    }
    writeln!(file, "{line}").with_context(|| format!("failed appending to {}", path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed syncing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::self_system::evolution::auto_distill::BenchmarkCase;
    use crate::self_system::evolution::negative_ledger::{
        NegativeDomain, NegativeOutcomeKind, RecordNegativeResultInput, record_negative_result,
    };

    #[tokio::test]
    async fn idle_tick_persists_private_last_report_and_history_jsonl() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let mut config = Config::default();
        config.workspace_dir = dir.path().to_path_buf();

        let report = run_autopilot_tick(&config, dir.path(), &AutopilotTickRequest::default())
            .await
            .expect("test: idle autopilot tick");

        assert_eq!(report.status, "idle");
        assert_eq!(report.recurring_failures, Vec::<String>::new());
        assert!(report.benchmark_report.is_none());
        assert!(report.s8_report.is_none());

        let last_path = autopilot_last_path(dir.path());
        let history_path = autopilot_history_path(dir.path());
        assert!(last_path.is_file(), "autopilot_last.json must exist");
        assert!(history_path.is_file(), "autopilot_history.jsonl must exist");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let last_mode = fs::metadata(&last_path).expect("test: last meta").permissions().mode() & 0o777;
            let hist_mode = fs::metadata(&history_path)
                .expect("test: history meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(last_mode, 0o600, "autopilot_last.json must be 0600");
            assert_eq!(hist_mode, 0o600, "autopilot_history.jsonl must be 0600");
        }

        let persisted: AutopilotTickReport =
            serde_json::from_str(&fs::read_to_string(&last_path).expect("test: read last"))
                .expect("test: parse last report");
        assert_eq!(persisted.tick_id, report.tick_id);
        assert_eq!(persisted.status, "idle");

        let history_raw = fs::read_to_string(&history_path).expect("test: read history");
        let lines: Vec<&str> = history_raw.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 1);
        let hist_row: AutopilotTickReport = serde_json::from_str(lines[0]).expect("test: parse history row");
        assert_eq!(hist_row.tick_id, report.tick_id);
    }

    #[tokio::test]
    async fn benchmark_pass_regression_detection_and_recurring_failures_observed() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let mut config = Config::default();
        config.workspace_dir = dir.path().to_path_buf();

        // 1. Seed a recurring failure (attempts >= 2) with no benchmark suite -> recurring_failures_observed.
        let neg_input = RecordNegativeResultInput {
            domain: NegativeDomain::L2Skill,
            subject: "coding:shell".to_string(),
            hypothesis: "run build with stale flags".to_string(),
            outcome_kind: NegativeOutcomeKind::Rejected,
            reason: "exit code 101 with key=sk-autopilot-secret1234567890".to_string(),
        };
        record_negative_result(dir.path(), &neg_input).expect("test: first negative");
        record_negative_result(dir.path(), &neg_input).expect("test: second negative");

        let recurring_report = run_autopilot_tick(&config, dir.path(), &AutopilotTickRequest::default())
            .await
            .expect("test: recurring failures tick");
        assert_eq!(recurring_report.status, "recurring_failures_observed");
        assert_eq!(recurring_report.recurring_failures.len(), 1);
        assert!(
            !recurring_report.recurring_failures[0].contains("sk-autopilot-secret1234567890"),
            "recurring failure summary must redact secrets"
        );
        assert!(recurring_report.recurring_failures[0].contains("[REDACTED]"));

        // 2. Install immutable `default_suite.json` checking a workspace fixture file where both cases pass.
        let bench_root = benchmarks_dir(dir.path());
        fs::create_dir_all(&bench_root).expect("test: create benchmarks dir");
        let fixture_file = dir.path().join("case_b_state.txt");
        fs::write(&fixture_file, "ok-b\n").expect("test: write initial fixture");

        let default_suite_path = bench_root.join("default_suite.json");
        let immutable_suite = BenchmarkSuiteManifest {
            suite_id: "autopilot-holdout".to_string(),
            cases: vec![
                BenchmarkCase {
                    id: "case-a".to_string(),
                    description: "first check".to_string(),
                    workdir: None,
                    command: "printf 'ok-a'".to_string(),
                    expected_substring: Some("ok-a".to_string()),
                    timeout_secs: Some(10),
                },
                BenchmarkCase {
                    id: "case-b".to_string(),
                    description: "second check reading fixture".to_string(),
                    workdir: Some(dir.path().to_path_buf()),
                    command: "cat case_b_state.txt".to_string(),
                    expected_substring: Some("ok-b".to_string()),
                    timeout_secs: Some(10),
                },
            ],
        };
        fs::write(
            &default_suite_path,
            serde_json::to_vec_pretty(&immutable_suite).expect("test: serialize suite"),
        )
        .expect("test: write default_suite.json");

        let pass_report = run_autopilot_tick(&config, dir.path(), &AutopilotTickRequest::default())
            .await
            .expect("test: benchmark pass tick");
        assert_eq!(pass_report.status, "benchmark_passed");
        let pass_bench = pass_report.benchmark_report.expect("test: benchmark report present");
        assert!(pass_bench.gate_passed);
        assert_eq!(pass_bench.candidate_passed, 2);
        assert_eq!(pass_bench.case_results, vec![true, true]);

        // 3. Regress the target artifact while keeping `default_suite.json` immutable; autopilot
        //    locates the identity-matched prior baseline report and flags `regression_detected`.
        fs::write(&fixture_file, "broken\n").expect("test: regress fixture");

        let regressed_report = run_autopilot_tick(&config, dir.path(), &AutopilotTickRequest::default())
            .await
            .expect("test: regression detection tick");
        assert_eq!(regressed_report.status, "regression_detected");
        let reg_bench = regressed_report
            .benchmark_report
            .expect("test: regressed benchmark report present");
        assert!(!reg_bench.gate_passed);
        assert_eq!(reg_bench.baseline_status, "matched");
        assert_eq!(reg_bench.regressed_cases, vec!["case-b"]);

        // 4. A consecutive tick while still regressed MUST keep reporting `regression_detected`
        //    against the accepted passing baseline (never absorbing the failed 1/2 snapshot).
        let still_regressed = run_autopilot_tick(&config, dir.path(), &AutopilotTickRequest::default())
            .await
            .expect("test: consecutive regression tick");
        assert_eq!(
            still_regressed.status, "regression_detected",
            "regressed snapshot must not replace accepted passing baseline (R22-EVO-O1)"
        );
        let still_bench = still_regressed
            .benchmark_report
            .expect("test: consecutive regressed benchmark report");
        assert!(!still_bench.gate_passed);
        assert_eq!(still_bench.baseline_status, "matched");
        assert_eq!(still_bench.regressed_cases, vec!["case-b"]);

        // History file recorded all 4 ticks.
        let history_raw = fs::read_to_string(autopilot_history_path(dir.path())).expect("test: read history");
        let line_count = history_raw.lines().filter(|l| !l.trim().is_empty()).count();
        assert_eq!(line_count, 4);
    }

    #[test]
    fn build_regression_s8_request_passes_all_failing_cases_and_suite_manifest() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let suite = BenchmarkSuiteManifest {
            suite_id: "multi-fail-suite".to_string(),
            cases: vec![
                BenchmarkCase {
                    id: "case-a".to_string(),
                    description: "wrong stdout".to_string(),
                    workdir: None,
                    command: "printf 'WRONG'".to_string(),
                    expected_substring: Some("RIGHT".to_string()),
                    timeout_secs: Some(5),
                },
                BenchmarkCase {
                    id: "case-b".to_string(),
                    description: "exit 1".to_string(),
                    workdir: None,
                    command: "exit 1".to_string(),
                    expected_substring: None,
                    timeout_secs: Some(5),
                },
                BenchmarkCase {
                    id: "case-c".to_string(),
                    description: "passing".to_string(),
                    workdir: None,
                    command: "printf 'OK'".to_string(),
                    expected_substring: Some("OK".to_string()),
                    timeout_secs: Some(5),
                },
            ],
        };
        let bench = run_benchmark_gate(dir.path(), &suite, None).expect("test: run gate");
        let failed = failing_case_ids(&suite, &bench);
        assert_eq!(failed, vec!["case-a", "case-b"]);

        let req = build_regression_s8_request(dir.path(), &suite, None, &bench, &failed, 3);
        assert_eq!(req.verification_mode, S8VerificationMode::SuiteVerification);
        assert_eq!(req.failure_cases.len(), 2);
        assert_eq!(req.failure_cases[0].id, "case-a");
        assert_eq!(req.failure_cases[0].expected_substring.as_deref(), Some("RIGHT"));
        assert_eq!(req.failure_cases[1].id, "case-b");
        assert_eq!(req.suite_manifest.as_ref(), Some(&suite));
        assert_eq!(
            req.suite_digest_sha256.as_deref(),
            Some(benchmark_suite_digest(&suite).as_str())
        );
    }

    fn candidate_g1_rules() -> RepairStrategyConfig {
        let mut weights = BTreeMap::new();
        weights.insert("test_regression".to_string(), 150);
        weights.insert("compilation".to_string(), 120);
        weights.insert("timeout".to_string(), 80);
        weights.insert("tool_error".to_string(), 60);
        weights.insert("config_drift".to_string(), 40);
        RepairStrategyConfig {
            classification_weights: weights,
            diagnostic_hint_priority: vec![
                "negative_ledger_pattern".to_string(),
                "failing_case_stderr".to_string(),
                "recent_diff_hunk".to_string(),
            ],
            retry_focus_order: vec![
                "test_regression".to_string(),
                "compilation".to_string(),
                "timeout".to_string(),
            ],
            max_focus_items: 2,
            prefer_minimal_patch: true,
        }
    }

    fn make_approval(
        id: &str,
        digest: &str,
        approved_at: chrono::DateTime<Utc>,
        expires_at: chrono::DateTime<Utc>,
    ) -> StrategyApprovalRecord {
        StrategyApprovalRecord {
            approval_id: id.to_string(),
            approved_by: "owner-verifier".to_string(),
            approved_at: approved_at.to_rfc3339(),
            expires_at: expires_at.to_rfc3339(),
            approved_digest_sha256: digest.to_string(),
        }
    }

    #[test]
    fn prx09_before_approval_g0_stays_unchanged_and_active_after_g1_staged() {
        let dir = tempfile::tempdir().expect("test: tempdir");

        let g0_loaded = load_active_strategy_with_receipt(dir.path(), "boot-run-0").expect("test: load G0");
        assert!(g0_loaded.receipt.enabled);
        assert_eq!(g0_loaded.receipt.loaded_version_id, "G0");
        assert_eq!(g0_loaded.receipt.parent_version_id, None);
        let g0_digest = g0_loaded.receipt.strategy_digest_sha256.clone();
        let g0_rules = g0_loaded.rules.expect("test: G0 rules present");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let evolve_dir = dir.path().join("self").join("evolve");
            let dir_mode = fs::metadata(&evolve_dir)
                .expect("test: evolve dir meta")
                .permissions()
                .mode()
                & 0o777;
            let reg_mode = fs::metadata(strategy_versions_path(dir.path()))
                .expect("test: reg meta")
                .permissions()
                .mode()
                & 0o777;
            let rcpt_mode = fs::metadata(strategy_load_receipt_path(dir.path()))
                .expect("test: receipt meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700, "self/evolve must be 0700");
            assert_eq!(reg_mode, 0o600, "strategy_versions.json must be 0600");
            assert_eq!(rcpt_mode, 0o600, "strategy_load_receipt.json must be 0600");
        }

        let g1_rules = candidate_g1_rules();
        let g1_record = StrategyGenerationRecord::new("G1", Some("G0".to_string()), "stage-run-1", g1_rules)
            .expect("test: build G1");
        assert_ne!(g1_record.strategy_digest_sha256, g0_digest);

        let staged = stage_strategy_version(dir.path(), g1_record).expect("test: stage G1");
        assert_eq!(staged.status, StrategyVersionStatus::Staged);
        assert_eq!(staged.parent_version_id.as_deref(), Some("G0"));

        // Activation before approval MUST be rejected; G0 stays active and untouched.
        let unapproved_err =
            activate_strategy_version(dir.path(), "G1", Utc::now()).expect_err("unapproved G1 must not activate");
        assert!(unapproved_err.to_string().contains("must be approved"));

        let reg = read_strategy_registry(dir.path())
            .expect("test: read registry")
            .expect("test: registry exists");
        assert_eq!(reg.active_version_id.as_deref(), Some("G0"));
        assert_eq!(reg.versions["G0"].status, StrategyVersionStatus::Active);
        assert_eq!(reg.versions["G1"].status, StrategyVersionStatus::Staged);

        let loaded_after_stage = load_active_strategy_with_receipt(dir.path(), "check-run-1").expect("test: reload G0");
        assert_eq!(loaded_after_stage.receipt.loaded_version_id, "G0");
        assert_eq!(loaded_after_stage.receipt.strategy_digest_sha256, g0_digest);
        assert_eq!(loaded_after_stage.rules, Some(g0_rules));
    }

    #[tokio::test]
    async fn prx09_approved_and_activated_g1_produces_matching_load_receipt_in_fresh_load() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let mut config = Config::default();
        config.workspace_dir = dir.path().to_path_buf();

        let g1_rules = candidate_g1_rules();
        let g1_record = StrategyGenerationRecord::new("G1", Some("G0".to_string()), "stage-g1", g1_rules.clone())
            .expect("test: build G1");
        let g1_digest = g1_record.strategy_digest_sha256.clone();

        // Staging G1 with parent=G0 on a fresh workspace bootstraps G0 as active without switching to G1.
        stage_strategy_version(dir.path(), g1_record).expect("test: stage G1");

        let now = Utc::now();
        let approval = make_approval(
            "appr-g1-001",
            &g1_digest,
            now - chrono::Duration::minutes(5),
            now + chrono::Duration::hours(2),
        );
        let approved = approve_strategy_version(dir.path(), "G1", approval).expect("test: approve G1");
        assert_eq!(approved.status, StrategyVersionStatus::Approved);

        // Approval alone must NOT flip active away from G0.
        let before_activate = read_strategy_registry(dir.path())
            .expect("test: read registry")
            .expect("test: registry present");
        assert_eq!(before_activate.active_version_id.as_deref(), Some("G0"));

        // Activate G1 within approval window.
        let activated = activate_strategy_version(dir.path(), "G1", now).expect("test: activate G1");
        assert_eq!(activated.status, StrategyVersionStatus::Active);

        // Fresh load simulating a new process proves G1 and its exact digest were loaded.
        let fresh_load = load_active_strategy_with_receipt(dir.path(), "next-gen-proc-1").expect("test: fresh load G1");
        assert!(fresh_load.receipt.enabled);
        assert_eq!(fresh_load.receipt.loaded_version_id, "G1");
        assert_eq!(fresh_load.receipt.parent_version_id.as_deref(), Some("G0"));
        assert_eq!(fresh_load.receipt.strategy_digest_sha256, g1_digest);
        assert_eq!(fresh_load.receipt.run_id, "next-gen-proc-1");
        assert_eq!(fresh_load.receipt.process_pid, std::process::id());
        assert_eq!(fresh_load.rules, Some(g1_rules));

        // Persisted receipt file matches verbatim.
        let persisted_receipt = read_strategy_load_receipt(dir.path())
            .expect("test: read receipt")
            .expect("test: receipt file present");
        assert_eq!(persisted_receipt, fresh_load.receipt);

        // Autopilot tick records G1 + digest in report and updates receipt with its tick_id.
        let tick = run_autopilot_tick(&config, dir.path(), &AutopilotTickRequest::default())
            .await
            .expect("test: tick under G1");
        assert_eq!(tick.active_strategy_version.as_deref(), Some("G1"));
        assert_eq!(tick.active_strategy_digest.as_deref(), Some(g1_digest.as_str()));

        let post_tick_receipt = read_strategy_load_receipt(dir.path())
            .expect("test: read post-tick receipt")
            .expect("test: post-tick receipt present");
        assert_eq!(post_tick_receipt.loaded_version_id, "G1");
        assert_eq!(post_tick_receipt.strategy_digest_sha256, g1_digest);
        assert_eq!(post_tick_receipt.run_id, tick.tick_id);
    }

    #[tokio::test]
    async fn prx09_regression_triggers_rollback_and_next_tick_proves_g0_restored() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let mut config = Config::default();
        config.workspace_dir = dir.path().to_path_buf();

        // 1. Seed immutable passing holdout benchmark suite under G0 baseline.
        let bench_root = benchmarks_dir(dir.path());
        fs::create_dir_all(&bench_root).expect("test: create benchmarks dir");
        let fixture_file = dir.path().join("target_state.txt");
        fs::write(&fixture_file, "healthy\n").expect("test: write healthy fixture");

        let suite = BenchmarkSuiteManifest {
            suite_id: "strategy-rollback-suite".to_string(),
            cases: vec![BenchmarkCase {
                id: "case-health".to_string(),
                description: "checks healthy fixture".to_string(),
                workdir: Some(dir.path().to_path_buf()),
                command: "cat target_state.txt".to_string(),
                expected_substring: Some("healthy".to_string()),
                timeout_secs: Some(10),
            }],
        };
        fs::write(
            bench_root.join("default_suite.json"),
            serde_json::to_vec_pretty(&suite).expect("test: serialize suite"),
        )
        .expect("test: write default_suite.json");

        let g0_tick = run_autopilot_tick(&config, dir.path(), &AutopilotTickRequest::default())
            .await
            .expect("test: baseline G0 tick");
        assert_eq!(g0_tick.status, "benchmark_passed");
        assert_eq!(g0_tick.active_strategy_version.as_deref(), Some("G0"));
        let g0_digest = g0_tick.active_strategy_digest.clone().expect("test: G0 digest");

        // 2. Stage, approve, and activate G1.
        let g1_rec = StrategyGenerationRecord::new("G1", Some("G0".to_string()), "stage-g1", candidate_g1_rules())
            .expect("test: build G1");
        let g1_digest = g1_rec.strategy_digest_sha256.clone();
        stage_strategy_version(dir.path(), g1_rec).expect("test: stage G1");
        let now = Utc::now();
        approve_strategy_version(
            dir.path(),
            "G1",
            make_approval(
                "appr-g1-rb",
                &g1_digest,
                now - chrono::Duration::minutes(1),
                now + chrono::Duration::hours(1),
            ),
        )
        .expect("test: approve G1");
        activate_strategy_version(dir.path(), "G1", now).expect("test: activate G1");

        // 3. Inject benchmark regression. Default patrol tick does NOT auto-rollback, only audits.
        fs::write(&fixture_file, "regressed\n").expect("test: regress fixture");
        let patrol_tick = run_autopilot_tick(&config, dir.path(), &AutopilotTickRequest::default())
            .await
            .expect("test: default patrol regression tick");
        assert_eq!(patrol_tick.status, "regression_detected");
        assert_eq!(patrol_tick.active_strategy_version.as_deref(), Some("G1"));
        assert!(
            patrol_tick
                .notes
                .iter()
                .any(|n| n.contains("non-baseline strategy `G1` active during benchmark regression"))
        );

        // 4. Opt-in rollback tick rolls back G1 -> G0.
        let rollback_req = AutopilotTickRequest {
            auto_rollback_strategy_on_regression: true,
            ..AutopilotTickRequest::default()
        };
        let rb_tick = run_autopilot_tick(&config, dir.path(), &rollback_req)
            .await
            .expect("test: opt-in rollback tick");
        assert_eq!(rb_tick.status, "regression_rolled_back");
        assert_eq!(rb_tick.active_strategy_version.as_deref(), Some("G0"));
        assert_eq!(rb_tick.active_strategy_digest.as_deref(), Some(g0_digest.as_str()));

        let reg = read_strategy_registry(dir.path())
            .expect("test: read registry")
            .expect("test: registry present");
        assert_eq!(reg.active_version_id.as_deref(), Some("G0"));
        assert_eq!(reg.versions["G0"].status, StrategyVersionStatus::Active);
        assert_eq!(reg.versions["G1"].status, StrategyVersionStatus::RolledBack);
        assert!(
            reg.audit_log
                .iter()
                .any(|ev| ev.action == "rollback" && ev.version_id == "G0")
        );

        // 5. Next tick / fresh load confirms G0 is restored with matching G0 load receipt.
        let next_tick = run_autopilot_tick(&config, dir.path(), &AutopilotTickRequest::default())
            .await
            .expect("test: post-rollback tick");
        assert_eq!(next_tick.active_strategy_version.as_deref(), Some("G0"));
        assert_eq!(next_tick.active_strategy_digest.as_deref(), Some(g0_digest.as_str()));

        let receipt = read_strategy_load_receipt(dir.path())
            .expect("test: read receipt")
            .expect("test: receipt present");
        assert!(receipt.enabled);
        assert_eq!(receipt.loaded_version_id, "G0");
        assert_eq!(receipt.strategy_digest_sha256, g0_digest);
        assert_eq!(receipt.run_id, next_tick.tick_id);
    }

    #[tokio::test]
    async fn prx09_first_release_without_prior_version_rolls_back_to_disabled() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let mut config = Config::default();
        config.workspace_dir = dir.path().to_path_buf();

        // First-release strategy with parent_version_id == None on a brand-new workspace.
        let v1_rec = StrategyGenerationRecord::new("V1", None, "first-release-run", candidate_g1_rules())
            .expect("test: build V1");
        let v1_digest = v1_rec.strategy_digest_sha256.clone();
        stage_strategy_version(dir.path(), v1_rec).expect("test: stage V1");

        let now = Utc::now();
        approve_strategy_version(
            dir.path(),
            "V1",
            make_approval(
                "appr-v1",
                &v1_digest,
                now - chrono::Duration::minutes(1),
                now + chrono::Duration::hours(1),
            ),
        )
        .expect("test: approve V1");
        activate_strategy_version(dir.path(), "V1", now).expect("test: activate V1");

        let loaded_v1 = load_active_strategy_with_receipt(dir.path(), "load-v1").expect("test: load V1");
        assert!(loaded_v1.receipt.enabled);
        assert_eq!(loaded_v1.receipt.loaded_version_id, "V1");
        assert_eq!(loaded_v1.receipt.parent_version_id, None);

        // Rollback with no prior version must cleanly disable the component instead of crashing.
        let outcome = rollback_strategy_version(dir.path(), "first release regression detected", "rb-v1")
            .expect("test: rollback");
        assert_eq!(outcome.rolled_back_version_id, "V1");
        assert_eq!(outcome.restored_version_id, None);
        assert!(!outcome.enabled);
        assert!(!outcome.receipt.enabled);
        assert_eq!(outcome.receipt.loaded_version_id, "disabled");

        let reg = read_strategy_registry(dir.path())
            .expect("test: read registry")
            .expect("test: registry exists");
        assert!(!reg.enabled);
        assert_eq!(reg.active_version_id, None);
        assert_eq!(reg.versions["V1"].status, StrategyVersionStatus::Disabled);

        // Subsequent fresh load and autopilot tick stay cleanly disabled (never silently re-enabling).
        let after_load = load_active_strategy_with_receipt(dir.path(), "load-after-disable").expect("test: reload");
        assert!(!after_load.receipt.enabled);
        assert_eq!(after_load.rules, None);

        let tick = run_autopilot_tick(&config, dir.path(), &AutopilotTickRequest::default())
            .await
            .expect("test: disabled autopilot tick");
        assert_eq!(tick.active_strategy_version, None);
        assert_eq!(tick.active_strategy_digest, None);
        assert!(tick.notes.iter().any(|n| n.contains("disabled")));
    }

    #[test]
    fn prx09_expired_approval_is_rejected_and_g0_stays_untouched() {
        let dir = tempfile::tempdir().expect("test: tempdir");

        let g1_rec = StrategyGenerationRecord::new("G1", Some("G0".to_string()), "stage-exp", candidate_g1_rules())
            .expect("test: build G1");
        let g1_digest = g1_rec.strategy_digest_sha256.clone();
        stage_strategy_version(dir.path(), g1_rec).expect("test: stage G1");

        let now = Utc::now();
        let expired_approval = make_approval(
            "appr-expired",
            &g1_digest,
            now - chrono::Duration::hours(3),
            now - chrono::Duration::hours(1),
        );
        approve_strategy_version(dir.path(), "G1", expired_approval).expect("test: record approval");

        let reg_before = read_strategy_registry(dir.path())
            .expect("test: read before")
            .expect("test: registry present");
        let err = activate_strategy_version(dir.path(), "G1", now)
            .expect_err("expired approval must be rejected on activation");
        assert!(err.to_string().contains("expired"));

        let reg_after = read_strategy_registry(dir.path())
            .expect("test: read after")
            .expect("test: registry present");
        assert_eq!(
            reg_after, reg_before,
            "expired activation attempt must not mutate registry"
        );
        assert_eq!(reg_after.active_version_id.as_deref(), Some("G0"));

        let loaded = load_active_strategy_with_receipt(dir.path(), "verify-g0").expect("test: load G0");
        assert_eq!(loaded.receipt.loaded_version_id, "G0");
        assert_eq!(loaded.rules, Some(RepairStrategyConfig::default()));
    }

    #[test]
    fn prx09_duplicate_activation_of_active_g1_rejected_without_corrupting_lineage() {
        let dir = tempfile::tempdir().expect("test: tempdir");

        let g1_rec = StrategyGenerationRecord::new("G1", Some("G0".to_string()), "stage-dup", candidate_g1_rules())
            .expect("test: build G1");
        let g1_digest = g1_rec.strategy_digest_sha256.clone();
        stage_strategy_version(dir.path(), g1_rec).expect("test: stage G1");

        let now = Utc::now();
        approve_strategy_version(
            dir.path(),
            "G1",
            make_approval(
                "appr-dup",
                &g1_digest,
                now - chrono::Duration::minutes(1),
                now + chrono::Duration::hours(1),
            ),
        )
        .expect("test: approve G1");
        activate_strategy_version(dir.path(), "G1", now).expect("test: first activation succeeds");

        let reg_before = read_strategy_registry(dir.path())
            .expect("test: read before")
            .expect("test: registry present");
        assert_eq!(reg_before.active_version_id.as_deref(), Some("G1"));
        assert_eq!(reg_before.previous_active_version_id.as_deref(), Some("G0"));

        let dup_err = activate_strategy_version(dir.path(), "G1", now)
            .expect_err("duplicate activation of active G1 must be rejected");
        assert!(dup_err.to_string().contains("already active"));

        let reg_after = read_strategy_registry(dir.path())
            .expect("test: read after")
            .expect("test: registry present");
        assert_eq!(
            reg_after, reg_before,
            "duplicate activation must not corrupt previous_active_version_id or duplicate audit history"
        );
    }

    #[tokio::test]
    async fn prx09_default_patrol_tick_with_active_strategy_never_mutates_live_git_repo() {
        use std::process::Command;

        let dir = tempfile::tempdir().expect("test: tempdir");
        let repo_dir = dir.path().join("live_repo");
        let ws_dir = dir.path().join("workspace");
        fs::create_dir_all(&repo_dir).expect("test: create repo dir");
        fs::create_dir_all(&ws_dir).expect("test: create ws dir");

        let run_git = |args: &[&str]| -> String {
            let output = Command::new("git")
                .args(args)
                .current_dir(&repo_dir)
                .output()
                .expect("test: run git");
            assert!(
                output.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };

        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test User"]);
        let tracked = repo_dir.join("tracked.txt");
        fs::write(&tracked, "immutable live content\n").expect("test: write tracked");
        run_git(&["add", "tracked.txt"]);
        run_git(&["commit", "-q", "-m", "initial commit"]);

        let head_before = run_git(&["rev-parse", "HEAD"]);
        let status_before = run_git(&["status", "--porcelain"]);
        assert_eq!(status_before, "");

        // Activate G1 and seed recurring failure so the strategy classifier actively runs.
        let g1_rec = StrategyGenerationRecord::new("G1", Some("G0".to_string()), "stage-patrol", candidate_g1_rules())
            .expect("test: build G1");
        let g1_digest = g1_rec.strategy_digest_sha256.clone();
        stage_strategy_version(&ws_dir, g1_rec).expect("test: stage G1");
        let now = Utc::now();
        approve_strategy_version(
            &ws_dir,
            "G1",
            make_approval(
                "appr-patrol",
                &g1_digest,
                now - chrono::Duration::minutes(1),
                now + chrono::Duration::hours(1),
            ),
        )
        .expect("test: approve G1");
        activate_strategy_version(&ws_dir, "G1", now).expect("test: activate G1");

        let neg = RecordNegativeResultInput {
            domain: NegativeDomain::L2Skill,
            subject: "cargo:build".to_string(),
            hypothesis: "retry test run".to_string(),
            outcome_kind: NegativeOutcomeKind::Rejected,
            reason: "test failed: benchmark regression in case-1".to_string(),
        };
        record_negative_result(&ws_dir, &neg).expect("test: neg 1");
        record_negative_result(&ws_dir, &neg).expect("test: neg 2");

        let mut config = Config::default();
        config.workspace_dir = ws_dir.clone();
        let req = AutopilotTickRequest {
            repo_root: Some(repo_dir.clone()),
            ..AutopilotTickRequest::default()
        };
        let report = run_autopilot_tick(&config, &ws_dir, &req)
            .await
            .expect("test: patrol tick");
        assert_eq!(report.active_strategy_version.as_deref(), Some("G1"));
        assert_eq!(report.active_strategy_digest.as_deref(), Some(g1_digest.as_str()));
        assert!(
            report
                .notes
                .iter()
                .any(|n| n.contains("strategy `G1` classified") && n.contains("test_regression")),
            "expected G1 selector classification note, got: {:?}",
            report.notes
        );

        // Live git repository MUST remain byte-for-byte untouched.
        assert_eq!(run_git(&["rev-parse", "HEAD"]), head_before);
        assert_eq!(run_git(&["status", "--porcelain"]), "");
        assert_eq!(
            fs::read_to_string(&tracked).expect("test: read tracked"),
            "immutable live content\n"
        );
    }
}
