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

    // 1. Scan Negative-Result Ledger for recurring failure patterns.
    let threshold = u64::from(req.recurring_failure_threshold.max(MIN_RECURRING_THRESHOLD));
    let recurring_failures = collect_recurring_failures(workspace_dir, threshold)?;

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
        notes,
    };

    // 4. Persist report atomically and append JSONL history entry.
    persist_autopilot_report(workspace_dir, &report)?;
    Ok(report)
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
}
