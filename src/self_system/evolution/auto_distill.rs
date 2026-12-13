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

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::lessons::{LessonSource, RecordLessonInput, record_lesson};
use super::negative_ledger::{
    NegativeDomain, NegativeOutcomeKind, RecordNegativeResultInput, record_negative_result_with_count,
};
use crate::runtime::RuntimeAdapter;
use crate::runtime::native::NativeRuntime;
use crate::security::redaction::redact_secrets;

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
}

/// Manifest describing a quantitative holdout benchmark suite.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkSuiteManifest {
    pub suite_id: String,
    pub cases: Vec<BenchmarkCase>,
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
/// against optional `baseline_results`, persist the JSON report under
/// `<workspace>/self/evolution/benchmarks/<suite_id>-<ts>.json`, and return the verdict.
#[allow(clippy::cast_precision_loss)]
pub fn run_benchmark_gate(
    workspace_dir: &Path,
    suite: &BenchmarkSuiteManifest,
    baseline_results: Option<&[bool]>,
) -> Result<BenchmarkGateReport> {
    let suite_id = suite.suite_id.trim();
    if suite_id.is_empty() {
        bail!("benchmark suite_id must not be empty");
    }
    if let Some(base) = baseline_results
        && base.len() != suite.cases.len()
    {
        bail!(
            "baseline_results length ({}) does not match suite cases length ({})",
            base.len(),
            suite.cases.len()
        );
    }

    let started = Instant::now();
    let bench_root = benchmarks_dir(workspace_dir);
    write_private_dir(&bench_root)?;

    let scratch_root = bench_root.join(format!(".run-{}", Uuid::new_v4().simple()));
    write_private_dir(&scratch_root)?;
    let _scratch_guard = DirCleanupGuard {
        path: scratch_root.clone(),
    };

    let runtime = NativeRuntime::new();
    let mut case_results = Vec::with_capacity(suite.cases.len());

    for (idx, case) in suite.cases.iter().enumerate() {
        let case_workdir = if let Some(ref custom_dir) = case.workdir {
            custom_dir.clone()
        } else {
            let isolated = scratch_root.join(format!("case-{idx}"));
            write_private_dir(&isolated)?;
            isolated
        };

        let passed = execute_benchmark_case(runtime, case, &case_workdir);
        case_results.push(passed);
    }

    let total_cases = suite.cases.len();
    let candidate_passed = case_results.iter().filter(|&&ok| ok).count();
    let candidate_pass_rate = if total_cases == 0 {
        0.0
    } else {
        (candidate_passed as f64) / (total_cases as f64)
    };

    let mut regressed_cases = Vec::new();
    let mut improved_cases = Vec::new();
    let (baseline_passed, baseline_pass_rate, delta_pass_rate, gate_passed) = baseline_results.map_or_else(
        || {
            let passed = total_cases > 0 && candidate_passed == total_cases;
            (0, 0.0, candidate_pass_rate, passed)
        },
        |base| {
            let base_pass = base.iter().filter(|&&ok| ok).count();
            let base_rate = if total_cases == 0 {
                0.0
            } else {
                (base_pass as f64) / (total_cases as f64)
            };
            let delta = candidate_pass_rate - base_rate;
            for (case, (&was_ok, &now_ok)) in suite.cases.iter().zip(base.iter().zip(case_results.iter())) {
                if was_ok && !now_ok {
                    regressed_cases.push(case.id.clone());
                } else if !was_ok && now_ok {
                    improved_cases.push(case.id.clone());
                }
            }
            let passed = total_cases > 0 && regressed_cases.is_empty() && delta >= 0.0;
            (base_pass, base_rate, delta, passed)
        },
    );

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
    };

    persist_benchmark_report(&bench_root, &report)?;
    Ok(report)
}

/// Load a [`BenchmarkSuiteManifest`] JSON file from disk.
pub fn load_benchmark_suite(path: &Path) -> Result<BenchmarkSuiteManifest> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed reading benchmark suite manifest {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("failed parsing benchmark suite manifest {}", path.display()))
}

/// Load baseline per-case boolean outcomes from either a persisted [`BenchmarkGateReport`]
/// JSON file (via `case_results`) or a raw JSON boolean array (`[true, false, ...]`).
pub fn load_baseline_results(path: &Path) -> Result<Vec<bool>> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed reading baseline benchmark report {}", path.display()))?;
    if let Ok(results) = serde_json::from_str::<Vec<bool>>(&raw) {
        return Ok(results);
    }
    let report: BenchmarkGateReport = serde_json::from_str(&raw)
        .with_context(|| format!("failed parsing baseline benchmark report {}", path.display()))?;
    if report.case_results.is_empty() && report.total_cases > 0 {
        bail!(
            "baseline benchmark report {} has no per-case `case_results` array",
            path.display()
        );
    }
    Ok(report.case_results)
}

fn execute_benchmark_case(runtime: NativeRuntime, case: &BenchmarkCase, workdir: &Path) -> bool {
    if !workdir.is_dir() || case.command.trim().is_empty() {
        return false;
    }
    let Ok(tokio_cmd) = runtime.build_shell_command(&case.command, workdir) else {
        return false;
    };
    let mut std_cmd = tokio_cmd.into_std();
    std_cmd.stdin(Stdio::null());
    strip_secret_env(&mut std_cmd);

    let Ok(output) = std_cmd.output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    if let Some(ref needle) = case.expected_substring {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stdout.contains(needle.as_str()) && !stderr.contains(needle.as_str()) {
            return false;
        }
    }
    true
}

fn strip_secret_env(cmd: &mut std::process::Command) {
    for (key, _) in std::env::vars_os() {
        if let Some(name) = key.to_str() {
            let upper = name.to_ascii_uppercase();
            if upper.starts_with("OPENPRX_")
                || upper.starts_with("MINIMAX_OAUTH_")
                || upper.ends_with("_API_KEY")
                || upper.ends_with("_SECRET")
                || upper.ends_with("_TOKEN")
            {
                cmd.env_remove(&key);
            }
        }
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
        "s8" | "s8_code_proposal" | "code" | "rust" => NegativeDomain::S8CodeProposal,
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
                },
                BenchmarkCase {
                    id: "case-fail".to_string(),
                    description: "exits non-zero".to_string(),
                    workdir: None,
                    command: "exit 1".to_string(),
                    expected_substring: None,
                },
            ],
        };

        // Improvement over baseline [false, false] -> candidate [true, false]: passes gate!
        let improved =
            run_benchmark_gate(dir.path(), &suite, Some(&[false, false])).expect("test: improvement benchmark run");
        assert!(improved.gate_passed, "test: pure improvement must pass gate");
        assert_eq!(improved.baseline_passed, 0);
        assert_eq!(improved.candidate_passed, 1);
        assert_eq!(improved.total_cases, 2);
        assert!(improved.delta_pass_rate > 0.49);
        assert_eq!(improved.improved_cases, vec!["case-ok"]);
        assert_eq!(improved.regressed_cases, Vec::<String>::new());
        assert_eq!(improved.case_results, vec![true, false]);

        // Regression vs baseline [true, true] -> candidate [true, false]: fails gate!
        let regressed =
            run_benchmark_gate(dir.path(), &suite, Some(&[true, true])).expect("test: regression benchmark run");
        assert!(!regressed.gate_passed, "test: regression must fail gate");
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
        assert_eq!(loaded_baseline, vec![true, false]);
    }
}
