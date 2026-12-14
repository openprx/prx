//! Automatic Turn Outcome Distillation and Quantitative Holdout Benchmark Gate.
//!
//! Provides two closed-loop self-evolution primitives:
//! 1. [`distill_turn_outcome`]: redacts secrets from failure traces and resolutions,
//!    records deduplicated negative entries into the Negative-Result Ledger, and
//!    distills actionable guidance into the Unified Operational Lesson Layer so
//!    future sessions automatically receive the guidance via `runtime_prompt.rs`.
//! 2. [`run_benchmark_gate`]: executes a deterministic holdout [`BenchmarkSuiteManifest`]
//!    in isolated per-case working directories, computes pass-rate deltas and exact
//!    case-level regressions/improvements against an optional baseline, enforces a
//!    non-regression gate, and persists the JSON report under
//!    `<workspace>/self/evolution/benchmarks/<suite_id>-<ts>.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::lessons::{LessonSource, RecordLessonInput, record_lesson};
use super::negative_ledger::{
    NegativeDomain, NegativeOutcomeKind, RecordNegativeResultInput, record_negative_result_with_count,
};
use crate::runtime::native::NativeRuntime;
use crate::runtime::shell_process::{ShellProcessAdapter, ShellProcessError, ShellProcessRequest};
use crate::security::redaction::redact_secrets;

/// Default per-case timeout when [`BenchmarkCase::timeout_secs`] is omitted.
pub const DEFAULT_BENCHMARK_CASE_TIMEOUT_SECS: u64 = 120;

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Request to distill a completed/failed turn or user correction into durable evolution memory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DistillOutcomeRequest {
    pub task_summary: String,
    pub failure_trace: Option<String>,
    pub resolution_summary: Option<String>,
    pub domain: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Number of observed failures represented by this request (`0` or `1` counts as `1`).
    #[serde(default)]
    pub failure_occurrences: u32,
    /// True when the caller already redacted secrets before truncating inputs.
    #[serde(default)]
    pub pre_redacted: bool,
}

/// Receipt returned after distilling a turn outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DistillOutcomeReport {
    pub lesson_id: Option<String>,
    pub negative_id: Option<String>,
    pub redacted: bool,
}

/// One executable holdout benchmark case.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkCase {
    pub id: String,
    pub description: String,
    #[serde(default)]
    pub workdir: Option<PathBuf>,
    pub command: String,
    #[serde(default)]
    pub expected_substring: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Manifest describing a quantitative holdout benchmark suite.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkSuiteManifest {
    pub suite_id: String,
    pub cases: Vec<BenchmarkCase>,
}

/// Detailed execution outcome of a single [`BenchmarkCase`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkCaseExecution {
    pub case_id: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub missing_expected_substring: bool,
    pub diagnostics: String,
}

/// Identity-keyed outcome for one [`BenchmarkCase`], bound to its canonical content digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkCaseOutcome {
    pub case_id: String,
    pub passed: bool,
    pub case_digest: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub timed_out: bool,
}

/// Provenance metadata describing the environment/context of a benchmark evaluation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkEvalMetadata {
    #[serde(default)]
    pub environment_digest: String,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub budget_limit: Option<String>,
    #[serde(default)]
    pub commit_digest: Option<String>,
}

/// Keyed baseline snapshot used for strict identity-paired benchmark comparisons.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkBaselineSnapshot {
    #[serde(default)]
    pub suite_id: String,
    #[serde(default)]
    pub suite_digest: String,
    #[serde(default)]
    pub case_outcomes: BTreeMap<String, BenchmarkCaseOutcome>,
    #[serde(default)]
    pub evaluation_meta: BenchmarkEvalMetadata,
    /// True when loaded from a legacy positional boolean array or report lacking keyed outcomes.
    #[serde(default)]
    pub legacy_positional_array: bool,
}

/// Quantitative comparison report produced by [`run_benchmark_gate`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkGateReport {
    pub suite_id: String,
    pub baseline_passed: usize,
    pub candidate_passed: usize,
    pub total_cases: usize,
    pub baseline_pass_rate: f64,
    pub candidate_pass_rate: f64,
    pub delta_pass_rate: f64,
    pub regressed_cases: Vec<String>,
    pub improved_cases: Vec<String>,
    pub gate_passed: bool,
    pub total_duration_ms: u64,
    #[serde(default)]
    pub case_results: Vec<bool>,
    #[serde(default)]
    pub case_outcomes: BTreeMap<String, BenchmarkCaseOutcome>,
    #[serde(default)]
    pub suite_digest: String,
    #[serde(default)]
    pub evaluation_meta: BenchmarkEvalMetadata,
    #[serde(default)]
    pub baseline_status: String,
    #[serde(default)]
    pub outcome_classification: String,
}

impl BenchmarkGateReport {
    /// Convert this report into a keyed [`BenchmarkBaselineSnapshot`] for subsequent paired runs.
    #[must_use]
    pub fn to_baseline_snapshot(&self) -> BenchmarkBaselineSnapshot {
        let legacy_positional_array =
            self.case_outcomes.is_empty() && (!self.case_results.is_empty() || self.total_cases > 0);
        BenchmarkBaselineSnapshot {
            suite_id: self.suite_id.clone(),
            suite_digest: self.suite_digest.clone(),
            case_outcomes: self.case_outcomes.clone(),
            evaluation_meta: self.evaluation_meta.clone(),
            legacy_positional_array,
        }
    }
}

/// Compute a deterministic SHA-256 digest over a [`BenchmarkCase`]'s execution identity
/// (`id`, `command`, `workdir`, `expected_substring`, `timeout_secs`).
#[must_use]
pub fn benchmark_case_digest(case: &BenchmarkCase) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"prx-benchmark-case-v1\0");
    hash_len_prefixed(&mut hasher, case.id.as_bytes());
    hash_len_prefixed(&mut hasher, case.command.as_bytes());
    match case.workdir.as_ref() {
        Some(dir) => {
            hasher.update(b"\x01");
            hash_len_prefixed(&mut hasher, dir.to_string_lossy().as_bytes());
        }
        None => hasher.update(b"\x00"),
    }
    match case.expected_substring.as_deref() {
        Some(needle) => {
            hasher.update(b"\x01");
            hash_len_prefixed(&mut hasher, needle.as_bytes());
        }
        None => hasher.update(b"\x00"),
    }
    match case.timeout_secs {
        Some(secs) => {
            hasher.update(b"\x01");
            hasher.update(secs.to_le_bytes());
        }
        None => hasher.update(b"\x00"),
    }
    hex::encode(hasher.finalize())
}

/// Compute an order-independent SHA-256 digest over a [`BenchmarkSuiteManifest`]'s
/// sorted `(case.id, benchmark_case_digest(case))` pairs.
#[must_use]
pub fn benchmark_suite_digest(suite: &BenchmarkSuiteManifest) -> String {
    let mut entries: Vec<(&str, String)> = suite
        .cases
        .iter()
        .map(|case| (case.id.as_str(), benchmark_case_digest(case)))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(&b.1)));

    let mut hasher = Sha256::new();
    hasher.update(b"prx-benchmark-suite-v1\0");
    hash_len_prefixed(&mut hasher, suite.suite_id.trim().as_bytes());
    hasher.update((entries.len() as u64).to_le_bytes());
    for (id, digest) in entries {
        hash_len_prefixed(&mut hasher, id.as_bytes());
        hash_len_prefixed(&mut hasher, digest.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Validate that a [`BenchmarkSuiteManifest`] has a non-empty `suite_id`, at least one case,
/// non-blank case IDs, and unique case IDs.
pub fn validate_benchmark_suite(suite: &BenchmarkSuiteManifest) -> std::result::Result<(), String> {
    if suite.suite_id.trim().is_empty() {
        return Err("benchmark suite_id must not be empty".to_string());
    }
    if suite.cases.is_empty() {
        return Err("benchmark suite must contain at least one case".to_string());
    }
    let mut seen = BTreeSet::new();
    for case in &suite.cases {
        let trimmed = case.id.trim();
        if trimmed.is_empty() {
            return Err("benchmark case id must not be empty".to_string());
        }
        if !seen.insert(trimmed.to_string()) {
            return Err(format!("duplicate benchmark case id `{}`", case.id));
        }
    }
    Ok(())
}

/// Build a keyed [`BenchmarkBaselineSnapshot`] from a suite and `(case_id, passed)` pairs.
#[must_use]
pub fn baseline_snapshot_from_outcomes(
    suite: &BenchmarkSuiteManifest,
    outcomes: &[(&str, bool)],
) -> BenchmarkBaselineSnapshot {
    let pass_map: BTreeMap<&str, bool> = outcomes.iter().copied().collect();
    let mut case_outcomes = BTreeMap::new();
    for case in &suite.cases {
        let passed = pass_map.get(case.id.as_str()).copied().unwrap_or(false);
        case_outcomes.insert(
            case.id.clone(),
            BenchmarkCaseOutcome {
                case_id: case.id.clone(),
                passed,
                case_digest: benchmark_case_digest(case),
                exit_code: Some(if passed { 0 } else { 1 }),
                timed_out: false,
            },
        );
    }
    BenchmarkBaselineSnapshot {
        suite_id: suite.suite_id.clone(),
        suite_digest: benchmark_suite_digest(suite),
        case_outcomes,
        evaluation_meta: default_eval_metadata(),
        legacy_positional_array: false,
    }
}

fn hash_len_prefixed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn default_eval_metadata() -> BenchmarkEvalMetadata {
    let mut hasher = Sha256::new();
    hasher.update(b"prx-eval-env-v1\0");
    hasher.update(std::env::consts::OS.as_bytes());
    hasher.update(b"\0");
    hasher.update(std::env::consts::ARCH.as_bytes());
    BenchmarkEvalMetadata {
        environment_digest: hex::encode(hasher.finalize()),
        model_id: None,
        budget_limit: None,
        commit_digest: None,
    }
}

/// Directory storing persisted quantitative benchmark gate reports.
#[must_use]
pub fn benchmarks_dir(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("evolution").join("benchmarks")
}

/// Redact secrets and distill a turn's failure trace and/or resolution into the
/// Negative-Result Ledger and Unified Operational Lesson Layer.
pub fn distill_turn_outcome(workspace_dir: &Path, req: &DistillOutcomeRequest) -> Result<DistillOutcomeReport> {
    if req.task_summary.trim().is_empty() {
        bail!("distill `--task` summary must not be empty");
    }

    let mut redacted = req.pre_redacted;
    let task_summary = redact_and_track(&req.task_summary, &mut redacted);
    let domain_clean = redact_and_track(&req.domain, &mut redacted);
    let failure_clean = req
        .failure_trace
        .as_deref()
        .map(|raw| redact_and_track(raw, &mut redacted))
        .filter(|s| !s.trim().is_empty());
    let resolution_clean = req
        .resolution_summary
        .as_deref()
        .map(|raw| redact_and_track(raw, &mut redacted))
        .filter(|s| !s.trim().is_empty());
    let clean_tags: Vec<String> = req
        .tags
        .iter()
        .map(|t| redact_and_track(t, &mut redacted))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();

    let scope_tag = if domain_clean.trim().is_empty() {
        "global".to_string()
    } else {
        domain_clean.trim().to_string()
    };

    let subject = if clean_tags.is_empty() {
        scope_tag.clone()
    } else {
        format!("{}:{}", scope_tag, clean_tags.join(","))
    };

    let negative_id = if let Some(ref trace) = failure_clean {
        let occurrences = u64::from(req.failure_occurrences.max(1));
        let entry = record_negative_result_with_count(
            workspace_dir,
            &RecordNegativeResultInput {
                domain: map_domain_to_negative(&scope_tag),
                subject,
                hypothesis: task_summary.clone(),
                outcome_kind: NegativeOutcomeKind::Rejected,
                reason: trace.clone(),
            },
            occurrences,
        )?;
        Some(entry.entry_id)
    } else {
        None
    };

    let lesson_id = if let Some(ref resolution) = resolution_clean {
        let source = if failure_clean.is_some() {
            LessonSource::RetryRecovery
        } else {
            LessonSource::UserCorrection
        };
        let lesson = record_lesson(
            workspace_dir,
            &RecordLessonInput {
                scope_tag,
                source,
                trigger: task_summary,
                guidance: resolution.clone(),
                evidence_id: negative_id.clone(),
                ttl_days: None,
            },
        )?;
        Some(lesson.lesson_id)
    } else {
        None
    };

    Ok(DistillOutcomeReport {
        lesson_id,
        negative_id,
        redacted,
    })
}

/// Execute a holdout [`BenchmarkSuiteManifest`] in isolated working directories, compare
/// against an optional identity-paired [`BenchmarkBaselineSnapshot`], persist the JSON report
/// under `<workspace>/self/evolution/benchmarks/<suite_id>-<ts>.json`, and return the verdict.
#[allow(clippy::cast_precision_loss)]
pub fn run_benchmark_gate(
    workspace_dir: &Path,
    suite: &BenchmarkSuiteManifest,
    baseline: Option<&BenchmarkBaselineSnapshot>,
) -> Result<BenchmarkGateReport> {
    let suite_id = suite.suite_id.trim();
    if suite_id.is_empty() {
        bail!("benchmark suite_id must not be empty");
    }

    let started = Instant::now();
    let bench_root = benchmarks_dir(workspace_dir);
    write_private_dir(&bench_root)?;

    let suite_digest = benchmark_suite_digest(suite);
    let evaluation_meta = default_eval_metadata();

    // Fail closed on invalid suites (empty, blank case_id, or duplicate case_id).
    if validate_benchmark_suite(suite).is_err() {
        let total_duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let report = BenchmarkGateReport {
            suite_id: suite_id.to_string(),
            baseline_passed: 0,
            candidate_passed: 0,
            total_cases: suite.cases.len(),
            baseline_pass_rate: 0.0,
            candidate_pass_rate: 0.0,
            delta_pass_rate: 0.0,
            regressed_cases: Vec::new(),
            improved_cases: Vec::new(),
            gate_passed: false,
            total_duration_ms,
            case_results: Vec::new(),
            case_outcomes: BTreeMap::new(),
            suite_digest,
            evaluation_meta,
            baseline_status: "invalid_suite".to_string(),
            outcome_classification: "invalid_suite".to_string(),
        };
        persist_benchmark_report(&bench_root, &report)?;
        return Ok(report);
    }

    let scratch_root = bench_root.join(format!(".run-{}", Uuid::new_v4().simple()));
    write_private_dir(&scratch_root)?;
    let _scratch_guard = DirCleanupGuard {
        path: scratch_root.clone(),
    };

    let mut case_results = Vec::with_capacity(suite.cases.len());
    let mut case_outcomes = BTreeMap::new();

    for (idx, case) in suite.cases.iter().enumerate() {
        let case_digest = benchmark_case_digest(case);
        let exec = match resolve_case_workdir(case, workspace_dir, None) {
            Ok(Some(custom_dir)) => execute_benchmark_case_detailed(case, &custom_dir),
            Ok(None) => {
                let isolated = scratch_root.join(format!("case-{idx}"));
                write_private_dir(&isolated)?;
                execute_benchmark_case_detailed(case, &isolated)
            }
            Err(err_msg) => BenchmarkCaseExecution {
                case_id: case.id.clone(),
                passed: false,
                exit_code: None,
                timed_out: false,
                missing_expected_substring: false,
                diagnostics: err_msg,
            },
        };
        case_results.push(exec.passed);
        case_outcomes.insert(
            case.id.clone(),
            BenchmarkCaseOutcome {
                case_id: case.id.clone(),
                passed: exec.passed,
                case_digest,
                exit_code: exec.exit_code,
                timed_out: exec.timed_out,
            },
        );
    }

    let total_cases = suite.cases.len();
    let candidate_passed = case_outcomes.values().filter(|out| out.passed).count();
    let candidate_pass_rate = if total_cases == 0 {
        0.0
    } else {
        (candidate_passed as f64) / (total_cases as f64)
    };

    let mut regressed_cases = Vec::new();
    let mut improved_cases = Vec::new();
    let (baseline_passed, baseline_pass_rate, delta_pass_rate, gate_passed, baseline_status, outcome_classification) =
        match baseline {
            None => {
                let all_pass = total_cases > 0 && candidate_passed == total_cases;
                let classification = if all_pass {
                    "no_regression_passing"
                } else {
                    "flat_non_passing"
                };
                (
                    0,
                    0.0,
                    candidate_pass_rate,
                    all_pass,
                    "missing_requires_parent_rerun".to_string(),
                    classification.to_string(),
                )
            }
            Some(base) if base.legacy_positional_array || base.case_outcomes.is_empty() => (
                0,
                0.0,
                0.0,
                false,
                "legacy_array_rejected".to_string(),
                "flat_non_passing".to_string(),
            ),
            Some(base) if !baseline_matches_suite(base, &suite_digest, &case_outcomes) => (
                0,
                0.0,
                0.0,
                false,
                "mismatched_requires_parent_rerun".to_string(),
                "flat_non_passing".to_string(),
            ),
            Some(base) => {
                let mut base_pass = 0usize;
                for (case_id, curr) in &case_outcomes {
                    let was_ok = base.case_outcomes.get(case_id).is_some_and(|prev| prev.passed);
                    if was_ok {
                        base_pass = base_pass.saturating_add(1);
                    }
                    if was_ok && !curr.passed {
                        regressed_cases.push(case_id.clone());
                    } else if !was_ok && curr.passed {
                        improved_cases.push(case_id.clone());
                    }
                }
                let base_rate = if total_cases == 0 {
                    0.0
                } else {
                    (base_pass as f64) / (total_cases as f64)
                };
                let delta = candidate_pass_rate - base_rate;

                let (classification, passed) = if !regressed_cases.is_empty() {
                    ("regressed", false)
                } else if !improved_cases.is_empty() && delta > 0.0 {
                    ("improved", true)
                } else if total_cases > 0 && candidate_passed == total_cases {
                    ("no_regression_passing", true)
                } else {
                    ("flat_non_passing", false)
                };

                (
                    base_pass,
                    base_rate,
                    delta,
                    passed,
                    "matched".to_string(),
                    classification.to_string(),
                )
            }
        };

    let total_duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let report = BenchmarkGateReport {
        suite_id: suite_id.to_string(),
        baseline_passed,
        candidate_passed,
        total_cases,
        baseline_pass_rate,
        candidate_pass_rate,
        delta_pass_rate,
        regressed_cases,
        improved_cases,
        gate_passed,
        total_duration_ms,
        case_results,
        case_outcomes,
        suite_digest,
        evaluation_meta,
        baseline_status,
        outcome_classification,
    };

    persist_benchmark_report(&bench_root, &report)?;
    Ok(report)
}

fn baseline_matches_suite(
    baseline: &BenchmarkBaselineSnapshot,
    suite_digest: &str,
    current_outcomes: &BTreeMap<String, BenchmarkCaseOutcome>,
) -> bool {
    if baseline.legacy_positional_array || baseline.case_outcomes.len() != current_outcomes.len() {
        return false;
    }
    if !baseline.suite_digest.is_empty() && baseline.suite_digest != suite_digest {
        return false;
    }
    current_outcomes.iter().all(|(case_id, curr)| {
        baseline
            .case_outcomes
            .get(case_id)
            .is_some_and(|prev| prev.case_id == curr.case_id && prev.case_digest == curr.case_digest)
    })
}

/// Load a [`BenchmarkSuiteManifest`] JSON file from disk.
pub fn load_benchmark_suite(path: &Path) -> Result<BenchmarkSuiteManifest> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed reading benchmark suite manifest {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("failed parsing benchmark suite manifest {}", path.display()))
}

/// Load a keyed [`BenchmarkBaselineSnapshot`] from a persisted [`BenchmarkGateReport`],
/// a [`BenchmarkBaselineSnapshot`], or a legacy raw boolean array (`[true, false, ...]`).
///
/// Legacy positional boolean arrays and reports lacking keyed `case_outcomes` are explicitly
/// flagged with `legacy_positional_array = true` so [`run_benchmark_gate`] rejects silent reuse
/// instead of misattributing results.
pub fn load_baseline_results(path: &Path) -> Result<BenchmarkBaselineSnapshot> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed reading baseline benchmark report {}", path.display()))?;
    if serde_json::from_str::<Vec<bool>>(&raw).is_ok() {
        return Ok(BenchmarkBaselineSnapshot {
            legacy_positional_array: true,
            ..BenchmarkBaselineSnapshot::default()
        });
    }
    if let Ok(report) = serde_json::from_str::<BenchmarkGateReport>(&raw) {
        return Ok(report.to_baseline_snapshot());
    }
    serde_json::from_str::<BenchmarkBaselineSnapshot>(&raw)
        .with_context(|| format!("failed parsing baseline benchmark report {}", path.display()))
}

/// Resolve a [`BenchmarkCase`]'s optional `workdir` relative to `base_dir`, rejecting `..`
/// path traversal and optionally remapping absolute paths rooted inside `remap_from_root`
/// into `base_dir` (for isolated worktrees).
pub fn resolve_case_workdir(
    case: &BenchmarkCase,
    base_dir: &Path,
    remap_from_root: Option<&Path>,
) -> std::result::Result<Option<PathBuf>, String> {
    let Some(ref custom) = case.workdir else {
        return Ok(None);
    };
    if custom.is_absolute() {
        if let Some(from_root) = remap_from_root {
            if let Ok(rel) = custom.strip_prefix(from_root) {
                return Ok(Some(base_dir.join(rel)));
            }
            if let (Ok(canon_custom), Ok(canon_root)) = (fs::canonicalize(custom), fs::canonicalize(from_root))
                && let Ok(rel) = canon_custom.strip_prefix(&canon_root)
            {
                return Ok(Some(base_dir.join(rel)));
            }
        }
        return Ok(Some(custom.clone()));
    }
    for comp in custom.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(format!(
                "benchmark case `{}` workdir `{}` escapes execution root",
                case.id,
                custom.display()
            ));
        }
    }
    Ok(Some(base_dir.join(custom)))
}

/// Execute a single [`BenchmarkCase`] asynchronously via [`ShellProcessAdapter`] with strict
/// timeout enforcement, secret env stripping, exit status verification, and `expected_substring`
/// checking across stdout/stderr.
pub async fn execute_benchmark_case_detailed_async(case: &BenchmarkCase, workdir: &Path) -> BenchmarkCaseExecution {
    if case.command.trim().is_empty() {
        return BenchmarkCaseExecution {
            case_id: case.id.clone(),
            passed: false,
            exit_code: None,
            timed_out: false,
            missing_expected_substring: false,
            diagnostics: format!("case `{}` command must not be empty", case.id),
        };
    }
    if !workdir.is_dir() {
        return BenchmarkCaseExecution {
            case_id: case.id.clone(),
            passed: false,
            exit_code: None,
            timed_out: false,
            missing_expected_substring: false,
            diagnostics: format!("case `{}` workdir does not exist: {}", case.id, workdir.display()),
        };
    }

    let timeout = Duration::from_secs(case.timeout_secs.unwrap_or(DEFAULT_BENCHMARK_CASE_TIMEOUT_SECS).max(1));
    let adapter = ShellProcessAdapter::new(Arc::new(NativeRuntime::new()));
    let req = ShellProcessRequest {
        command: &case.command,
        workspace_dir: workdir,
        timeout: Some(timeout),
        cancellation: None,
    };

    match adapter.execute_joined_full(req).await {
        Ok(outcome) => {
            let exit_code = outcome.status.code();
            let missing_expected_substring = case
                .expected_substring
                .as_deref()
                .is_some_and(|needle| !outcome.stdout.contains(needle) && !outcome.stderr.contains(needle));
            let passed = outcome.status.success() && !missing_expected_substring;
            let diagnostics = if passed {
                String::new()
            } else {
                let output = combine_case_output(&outcome.stdout, &outcome.stderr);
                if outcome.status.success() && missing_expected_substring {
                    format!(
                        "case `{}` exited 0 but missing expected substring `{}`\n{}",
                        case.id,
                        case.expected_substring.as_deref().unwrap_or(""),
                        output
                    )
                } else if missing_expected_substring {
                    format!(
                        "case `{}` exited {:?} and missing expected substring `{}`\n{}",
                        case.id,
                        exit_code,
                        case.expected_substring.as_deref().unwrap_or(""),
                        output
                    )
                } else {
                    format!("case `{}` exited {:?}\n{}", case.id, exit_code, output)
                }
            };
            BenchmarkCaseExecution {
                case_id: case.id.clone(),
                passed,
                exit_code,
                timed_out: false,
                missing_expected_substring,
                diagnostics,
            }
        }
        Err(ShellProcessError::Timeout(elapsed)) => BenchmarkCaseExecution {
            case_id: case.id.clone(),
            passed: false,
            exit_code: None,
            timed_out: true,
            missing_expected_substring: false,
            diagnostics: format!("case `{}` timed out after {}s", case.id, elapsed.as_secs()),
        },
        Err(err) => BenchmarkCaseExecution {
            case_id: case.id.clone(),
            passed: false,
            exit_code: None,
            timed_out: false,
            missing_expected_substring: false,
            diagnostics: format!("case `{}` execution error: {err}", case.id),
        },
    }
}

/// Synchronous wrapper around [`execute_benchmark_case_detailed_async`] safe to invoke both
/// outside and inside an active Tokio runtime.
pub fn execute_benchmark_case_detailed(case: &BenchmarkCase, workdir: &Path) -> BenchmarkCaseExecution {
    let run_isolated = || -> BenchmarkCaseExecution {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            return BenchmarkCaseExecution {
                case_id: case.id.clone(),
                passed: false,
                exit_code: None,
                timed_out: false,
                missing_expected_substring: false,
                diagnostics: format!("case `{}` failed initializing execution runtime", case.id),
            };
        };
        rt.block_on(execute_benchmark_case_detailed_async(case, workdir))
    };

    if tokio::runtime::Handle::try_current().is_ok() {
        let case_cloned = case.clone();
        let workdir_cloned = workdir.to_path_buf();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
                return BenchmarkCaseExecution {
                    case_id: case_cloned.id.clone(),
                    passed: false,
                    exit_code: None,
                    timed_out: false,
                    missing_expected_substring: false,
                    diagnostics: format!("case `{}` failed initializing execution runtime", case_cloned.id),
                };
            };
            rt.block_on(execute_benchmark_case_detailed_async(&case_cloned, &workdir_cloned))
        })
        .join()
        .unwrap_or_else(|_| BenchmarkCaseExecution {
            case_id: case.id.clone(),
            passed: false,
            exit_code: None,
            timed_out: false,
            missing_expected_substring: false,
            diagnostics: format!("case `{}` execution thread panicked", case.id),
        })
    } else {
        run_isolated()
    }
}

fn combine_case_output(stdout: &str, stderr: &str) -> String {
    match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (true, true) => "(no output)".to_string(),
        (false, true) => stdout.trim().to_string(),
        (true, false) => stderr.trim().to_string(),
        (false, false) => format!("stderr:\n{}\nstdout:\n{}", stderr.trim(), stdout.trim()),
    }
}

fn redact_and_track(raw: &str, redacted_flag: &mut bool) -> String {
    let cleaned = redact_secrets(raw);
    if cleaned != raw {
        *redacted_flag = true;
    }
    cleaned
}

fn map_domain_to_negative(domain: &str) -> NegativeDomain {
    match domain.trim().to_ascii_lowercase().as_str() {
        "l1" | "l1_calibration" | "calibration" => NegativeDomain::L1Calibration,
        "l3" | "l3_executable" | "executable" => NegativeDomain::L3Executable,
        "s8" | "s8_code_proposal" | "code" | "coding" | "rust" => NegativeDomain::S8CodeProposal,
        "replay" => NegativeDomain::Replay,
        _ => NegativeDomain::L2Skill,
    }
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

fn persist_benchmark_report(bench_root: &Path, report: &BenchmarkGateReport) -> Result<PathBuf> {
    let stem = sanitize_filename_stem(&report.suite_id);
    let ts = Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
    let path = bench_root.join(format!("{stem}-{ts}.json"));
    let bytes = serde_json::to_vec_pretty(report).context("failed serializing benchmark gate report")?;
    write_private_file(&path, &bytes)?;
    Ok(path)
}

struct DirCleanupGuard {
    path: PathBuf,
}

impl Drop for DirCleanupGuard {
    fn drop(&mut self) {
        if self.path.exists() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::self_system::evolution::lessons::{list_lessons, render_lesson_context};
    use crate::self_system::evolution::negative_ledger::list_negative_results;

    #[test]
    fn distill_redacts_secrets_and_writes_deduplicated_lesson_and_negative_entry() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let secret_key = "sk-proj-testsecret9876543210abcdef";
        let bearer_tok = "tok_supersecret_9988776655";

        let req = DistillOutcomeRequest {
            task_summary: "call provider API with clean auth header".to_string(),
            failure_trace: Some(format!(
                "HTTP 401 with key={secret_key} and Authorization: Bearer {bearer_tok}"
            )),
            resolution_summary: Some(format!(
                "load credentials via SecretStore instead of hardcoding {secret_key}"
            )),
            domain: "global".to_string(),
            tags: vec!["auth".to_string()],
            failure_occurrences: 1,
            pre_redacted: false,
        };

        let first = distill_turn_outcome(dir.path(), &req).expect("test: first distill");
        assert!(first.redacted, "test: secrets must be flagged as redacted");
        assert!(first.lesson_id.is_some(), "test: lesson must be created");
        assert!(first.negative_id.is_some(), "test: negative entry must be created");

        // Second identical call deduplicates both lesson and negative entry.
        let second = distill_turn_outcome(dir.path(), &req).expect("test: second distill");
        assert_eq!(first.lesson_id, second.lesson_id);
        assert_eq!(first.negative_id, second.negative_id);

        let lessons = list_lessons(dir.path(), Some("global"), false, 10).expect("test: list lessons");
        assert_eq!(lessons.len(), 1);
        let lesson = lessons.first().expect("test: single lesson");
        assert!(!lesson.guidance.contains(secret_key));
        assert!(lesson.guidance.contains("[REDACTED]"));

        // Verify runtime_prompt.rs query (`&["global"]`) picks up the distilled lesson.
        let rendered = render_lesson_context(dir.path(), &["global"], 8, 2400)
            .expect("test: render context")
            .expect("test: non-empty lesson block");
        assert!(rendered.contains(&lesson.lesson_id));
        assert!(!rendered.contains(secret_key));

        let negatives = list_negative_results(dir.path(), None, None, 10).expect("test: list negatives");
        assert_eq!(negatives.len(), 1);
        let neg = negatives.first().expect("test: single negative entry");
        assert_eq!(neg.attempts_count, 2);
        assert!(!neg.reason.contains(secret_key));
        assert!(!neg.reason.contains(bearer_tok));
        assert!(neg.reason.contains("[REDACTED]"));
    }

    #[test]
    fn benchmark_gate_detects_improvement_and_regression_and_persists_report() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let suite = BenchmarkSuiteManifest {
            suite_id: "holdout-core".to_string(),
            cases: vec![
                BenchmarkCase {
                    id: "case-ok".to_string(),
                    description: "prints expected token".to_string(),
                    workdir: None,
                    command: "printf 'verified-ok'".to_string(),
                    expected_substring: Some("verified-ok".to_string()),
                    timeout_secs: None,
                },
                BenchmarkCase {
                    id: "case-fail".to_string(),
                    description: "exits non-zero".to_string(),
                    workdir: None,
                    command: "exit 1".to_string(),
                    expected_substring: None,
                    timeout_secs: None,
                },
            ],
        };

        // Improvement over keyed baseline [false, false] -> candidate [true, false]: passes gate!
        let all_fail_base = baseline_snapshot_from_outcomes(&suite, &[("case-ok", false), ("case-fail", false)]);
        let improved =
            run_benchmark_gate(dir.path(), &suite, Some(&all_fail_base)).expect("test: improvement benchmark run");
        assert!(improved.gate_passed, "test: pure improvement must pass gate");
        assert_eq!(improved.baseline_status, "matched");
        assert_eq!(improved.outcome_classification, "improved");
        assert_eq!(improved.baseline_passed, 0);
        assert_eq!(improved.candidate_passed, 1);
        assert_eq!(improved.total_cases, 2);
        assert!(improved.delta_pass_rate > 0.49);
        assert_eq!(improved.improved_cases, vec!["case-ok"]);
        assert_eq!(improved.regressed_cases, Vec::<String>::new());
        assert_eq!(improved.case_results, vec![true, false]);
        assert_eq!(improved.case_outcomes.len(), 2);

        // Regression vs keyed baseline [true, true] -> candidate [true, false]: fails gate!
        let all_pass_base = baseline_snapshot_from_outcomes(&suite, &[("case-ok", true), ("case-fail", true)]);
        let regressed =
            run_benchmark_gate(dir.path(), &suite, Some(&all_pass_base)).expect("test: regression benchmark run");
        assert!(!regressed.gate_passed, "test: regression must fail gate");
        assert_eq!(regressed.baseline_status, "matched");
        assert_eq!(regressed.outcome_classification, "regressed");
        assert_eq!(regressed.baseline_passed, 2);
        assert_eq!(regressed.candidate_passed, 1);
        assert!(regressed.delta_pass_rate < -0.49);
        assert_eq!(regressed.regressed_cases, vec!["case-fail"]);
        assert_eq!(regressed.improved_cases, Vec::<String>::new());

        // Persisted JSON reports exist and round-trip via load_baseline_results.
        let persisted_files: Vec<PathBuf> = fs::read_dir(benchmarks_dir(dir.path()))
            .expect("test: read benchmarks dir")
            .filter_map(|e| e.ok().map(|entry| entry.path()))
            .filter(|p| p.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        assert!(!persisted_files.is_empty(), "test: at least one report JSON saved");
        let loaded_baseline =
            load_baseline_results(persisted_files.first().expect("test: report file")).expect("test: load baseline");
        assert!(!loaded_baseline.legacy_positional_array);
        assert_eq!(loaded_baseline.suite_digest, benchmark_suite_digest(&suite));
        assert_eq!(
            loaded_baseline.case_outcomes.get("case-ok").map(|o| o.passed),
            Some(true)
        );
        assert_eq!(
            loaded_baseline.case_outcomes.get("case-fail").map(|o| o.passed),
            Some(false)
        );
    }

    #[test]
    fn prx03_reordering_produces_identical_diff_and_mutation_rejects_baseline() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let case_a = BenchmarkCase {
            id: "case-a".to_string(),
            description: "passes".to_string(),
            workdir: None,
            command: "printf 'ALPHA'".to_string(),
            expected_substring: Some("ALPHA".to_string()),
            timeout_secs: Some(10),
        };
        let case_b = BenchmarkCase {
            id: "case-b".to_string(),
            description: "fails".to_string(),
            workdir: None,
            command: "exit 1".to_string(),
            expected_substring: None,
            timeout_secs: Some(10),
        };

        let suite_ab = BenchmarkSuiteManifest {
            suite_id: "order-test".to_string(),
            cases: vec![case_a.clone(), case_b.clone()],
        };
        let suite_ba = BenchmarkSuiteManifest {
            suite_id: "order-test".to_string(),
            cases: vec![case_b.clone(), case_a.clone()],
        };
        assert_eq!(benchmark_suite_digest(&suite_ab), benchmark_suite_digest(&suite_ba));

        let baseline = baseline_snapshot_from_outcomes(&suite_ab, &[("case-a", false), ("case-b", true)]);
        let report_ab = run_benchmark_gate(dir.path(), &suite_ab, Some(&baseline)).expect("test: ab run");
        let report_ba = run_benchmark_gate(dir.path(), &suite_ba, Some(&baseline)).expect("test: ba run");

        assert_eq!(report_ab.baseline_status, "matched");
        assert_eq!(report_ba.baseline_status, "matched");
        assert_eq!(report_ab.regressed_cases, report_ba.regressed_cases);
        assert_eq!(report_ab.improved_cases, report_ba.improved_cases);
        assert_eq!(report_ab.baseline_passed, report_ba.baseline_passed);
        assert_eq!(report_ab.candidate_passed, report_ba.candidate_passed);
        assert_eq!(report_ab.gate_passed, report_ba.gate_passed);
        assert_eq!(report_ab.regressed_cases, vec!["case-b"]);
        assert_eq!(report_ab.improved_cases, vec!["case-a"]);

        // Modifying expected_substring on same-count suite rejects baseline reuse.
        let mut modified_case_a = case_a.clone();
        modified_case_a.expected_substring = Some("ALPHA-V2".to_string());
        let mutated_suite = BenchmarkSuiteManifest {
            suite_id: "order-test".to_string(),
            cases: vec![modified_case_a, case_b.clone()],
        };
        let mutated_report = run_benchmark_gate(dir.path(), &mutated_suite, Some(&baseline)).expect("test: mutated");
        assert_eq!(mutated_report.baseline_status, "mismatched_requires_parent_rerun");
        assert!(!mutated_report.gate_passed);
        assert!(mutated_report.improved_cases.is_empty());
        assert!(mutated_report.regressed_cases.is_empty());

        // Replacing same-count case with different ID rejects baseline reuse.
        let replaced_suite = BenchmarkSuiteManifest {
            suite_id: "order-test".to_string(),
            cases: vec![
                case_a,
                BenchmarkCase {
                    id: "case-c".to_string(),
                    description: "replacement".to_string(),
                    workdir: None,
                    command: "printf 'OK'".to_string(),
                    expected_substring: Some("OK".to_string()),
                    timeout_secs: Some(10),
                },
            ],
        };
        let replaced_report = run_benchmark_gate(dir.path(), &replaced_suite, Some(&baseline)).expect("test: replaced");
        assert_eq!(replaced_report.baseline_status, "mismatched_requires_parent_rerun");
        assert!(!replaced_report.gate_passed);
    }

    #[test]
    fn prx03_rejects_legacy_array_flat_zero_and_empty_or_duplicate_suites() {
        let dir = tempfile::tempdir().expect("test: tempdir");
        let all_fail_suite = BenchmarkSuiteManifest {
            suite_id: "strict-gate".to_string(),
            cases: vec![
                BenchmarkCase {
                    id: "f1".to_string(),
                    description: "fails 1".to_string(),
                    workdir: None,
                    command: "exit 1".to_string(),
                    expected_substring: None,
                    timeout_secs: Some(10),
                },
                BenchmarkCase {
                    id: "f2".to_string(),
                    description: "fails 2".to_string(),
                    workdir: None,
                    command: "printf 'WRONG'".to_string(),
                    expected_substring: Some("RIGHT".to_string()),
                    timeout_secs: Some(10),
                },
            ],
        };

        // 0/2 vs 0/2 MUST mark flat_non_passing, zero improvement, gate_passed = false.
        let zero_base = baseline_snapshot_from_outcomes(&all_fail_suite, &[("f1", false), ("f2", false)]);
        let flat = run_benchmark_gate(dir.path(), &all_fail_suite, Some(&zero_base)).expect("test: 0/2 vs 0/2");
        assert_eq!(flat.baseline_status, "matched");
        assert_eq!(flat.outcome_classification, "flat_non_passing");
        assert!(!flat.gate_passed);
        assert!(flat.improved_cases.is_empty());
        assert_eq!(flat.delta_pass_rate, 0.0);

        // Legacy raw `[false, false]` JSON array cannot claim improvement even if candidate passes.
        let legacy_path = dir.path().join("legacy_baseline.json");
        fs::write(&legacy_path, "[false, false]").expect("test: write legacy array");
        let legacy_snapshot = load_baseline_results(&legacy_path).expect("test: load legacy array");
        assert!(legacy_snapshot.legacy_positional_array);

        let passing_suite = BenchmarkSuiteManifest {
            suite_id: "strict-gate".to_string(),
            cases: vec![
                BenchmarkCase {
                    id: "p1".to_string(),
                    description: "passes 1".to_string(),
                    workdir: None,
                    command: "printf 'OK'".to_string(),
                    expected_substring: Some("OK".to_string()),
                    timeout_secs: Some(10),
                },
                BenchmarkCase {
                    id: "p2".to_string(),
                    description: "passes 2".to_string(),
                    workdir: None,
                    command: "printf 'OK'".to_string(),
                    expected_substring: Some("OK".to_string()),
                    timeout_secs: Some(10),
                },
            ],
        };
        let legacy_report =
            run_benchmark_gate(dir.path(), &passing_suite, Some(&legacy_snapshot)).expect("test: legacy rejected");
        assert_eq!(legacy_report.baseline_status, "legacy_array_rejected");
        assert!(!legacy_report.gate_passed);
        assert!(legacy_report.improved_cases.is_empty());

        // Empty suite cannot pass.
        let empty_suite = BenchmarkSuiteManifest {
            suite_id: "empty-suite".to_string(),
            cases: Vec::new(),
        };
        let empty_report = run_benchmark_gate(dir.path(), &empty_suite, None).expect("test: empty suite");
        assert!(!empty_report.gate_passed);
        assert_eq!(empty_report.outcome_classification, "invalid_suite");

        // Duplicate case IDs cannot pass.
        let dup_suite = BenchmarkSuiteManifest {
            suite_id: "dup-suite".to_string(),
            cases: vec![
                BenchmarkCase {
                    id: "same".to_string(),
                    description: "first".to_string(),
                    workdir: None,
                    command: "true".to_string(),
                    expected_substring: None,
                    timeout_secs: None,
                },
                BenchmarkCase {
                    id: "same".to_string(),
                    description: "second".to_string(),
                    workdir: None,
                    command: "true".to_string(),
                    expected_substring: None,
                    timeout_secs: None,
                },
            ],
        };
        let dup_report = run_benchmark_gate(dir.path(), &dup_suite, None).expect("test: dup suite");
        assert!(!dup_report.gate_passed);
        assert_eq!(dup_report.outcome_classification, "invalid_suite");
    }

    #[test]
    fn prx02_case_executor_enforces_timeout_and_expected_substring() {
        let dir = tempfile::tempdir().expect("test: tempdir");

        let sub_case = BenchmarkCase {
            id: "sub-check".to_string(),
            description: "exits 0 with wrong stdout".to_string(),
            workdir: None,
            command: "printf 'WRONG'".to_string(),
            expected_substring: Some("RIGHT".to_string()),
            timeout_secs: Some(5),
        };
        let sub_res = execute_benchmark_case_detailed(&sub_case, dir.path());
        assert!(!sub_res.passed);
        assert_eq!(sub_res.exit_code, Some(0));
        assert!(!sub_res.timed_out);
        assert!(sub_res.missing_expected_substring);
        assert!(sub_res.diagnostics.contains("RIGHT"));

        let timeout_case = BenchmarkCase {
            id: "hang-check".to_string(),
            description: "sleeps past timeout".to_string(),
            workdir: None,
            command: "sleep 10".to_string(),
            expected_substring: None,
            timeout_secs: Some(1),
        };
        let timeout_res = execute_benchmark_case_detailed(&timeout_case, dir.path());
        assert!(!timeout_res.passed);
        assert!(timeout_res.timed_out);
        assert_eq!(timeout_res.exit_code, None);
    }

    #[test]
    fn prx05_coding_domain_maps_to_s8_code_proposal_negative_domain() {
        assert_eq!(map_domain_to_negative("coding"), NegativeDomain::S8CodeProposal);
        assert_eq!(map_domain_to_negative("CODING"), NegativeDomain::S8CodeProposal);
        assert_eq!(map_domain_to_negative("code"), NegativeDomain::S8CodeProposal);
        assert_eq!(map_domain_to_negative("rust"), NegativeDomain::S8CodeProposal);
        assert_eq!(map_domain_to_negative("s8"), NegativeDomain::S8CodeProposal);
    }
}
