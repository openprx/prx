//! S8 Closed-Loop Multi-Round Isolated-Worktree Sandbox Development Loop.
//!
//! Runs candidate unified diffs inside a detached, disposable Git worktree under
//! `<workspace>/self/evolution/s8_worktrees/<run_id>`, validates each round with an
//! operator-supplied verification command (`verify_cmd`), records every failed apply or
//! failed verification into the Negative-Result Ledger, feeds bounded error diagnostics
//! into subsequent refinement rounds, and stages a human-reviewable S8
//! [`CodeProposalRecord`] once verification succeeds — while guaranteeing the live
//! repository remains completely untouched and the temporary worktree is always removed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::auto_distill::{
    BenchmarkCase, BenchmarkCaseExecution, BenchmarkSuiteManifest, benchmark_case_digest, benchmark_suite_digest,
    execute_benchmark_case_detailed_async, resolve_case_workdir, validate_benchmark_suite,
};
use super::code_proposals::{
    CodeProposalRecord, CodeProposalRequest, CodeProposalStatus, CodeProposalVerification, create_code_proposal,
};
use super::lessons::render_lesson_context;
use super::negative_ledger::{
    NegativeDomain, NegativeOutcomeKind, RecordNegativeResultInput, record_negative_result, render_negative_constraints,
};
use crate::config::Config;
use crate::runtime::evolution_model::{EvolutionModel, EvolutionPurpose};
use crate::runtime::native::NativeRuntime;
use crate::runtime::shell_process::{ShellProcessAdapter, ShellProcessRequest, run_managed_output};
use crate::security::SideEffectGate;
use crate::security::git_launch::{GitScope, git_command};
use crate::security::policy::ResourceRiskLevel;
use crate::security::redaction::redact_secrets;
use crate::skills::lifecycle::{ProposerModel, TallyCounters};

const DEFAULT_MAX_ROUNDS: usize = 3;
const MIN_ROUNDS: usize = 1;
const MAX_ROUNDS: usize = 5;
const MAX_ERROR_TAIL_BYTES: usize = 4096;
const MAX_MODEL_FILE_SNIPPET_BYTES: usize = 12 * 1024;
const MAX_MODEL_CONTEXT_FILES: usize = 8;
const MAX_TRACKED_FILES_LISTED: usize = 200;
const VERIFY_CMD_TIMEOUT: Duration = Duration::from_secs(300);

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Verification depth requested for an S8 sandbox loop run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum S8VerificationMode {
    /// Single command fast check (cannot promote; at most [`ProposalVerificationTier::FastCheckStaged`]).
    #[default]
    FastCheck,
    /// Multi-case failure verification + parent-vs-candidate dual-worktree regression & holdout.
    SuiteVerification,
}

/// Fail-closed promotion readiness tier for an S8 sandbox candidate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalVerificationTier {
    #[default]
    DraftOnly,
    FastCheckStaged,
    RegressionVerified,
    Promotable,
}

impl ProposalVerificationTier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DraftOnly => "draft_only",
            Self::FastCheckStaged => "fast_check_staged",
            Self::RegressionVerified => "regression_verified",
            Self::Promotable => "promotable",
        }
    }
}

/// Parent-vs-candidate comparison row for one benchmark case.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseComparisonEntry {
    pub suite_kind: String,
    pub case_id: String,
    pub case_digest: String,
    pub parent_passed: Option<bool>,
    pub candidate_passed: bool,
    pub status: String,
    pub parent_exit_code: Option<i32>,
    pub candidate_exit_code: Option<i32>,
    pub candidate_timed_out: bool,
}

/// Provenance and fail-closed promotion evidence recorded for an S8 run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalVerificationEvidence {
    pub tier: ProposalVerificationTier,
    pub promotable: bool,
    #[serde(default)]
    pub promotion_block_reasons: Vec<String>,
    pub parent_commit: String,
    pub patch_sha256: String,
    pub parent_artifact_digest: String,
    pub candidate_artifact_digest: String,
    pub original_failures_reverified: bool,
    pub full_regression_passed: bool,
    pub holdout_passed: bool,
    #[serde(default)]
    pub per_case_diff: Vec<CaseComparisonEntry>,
    pub original_repo_clean: bool,
}

/// Request configuring an S8 closed-loop isolated-worktree verification run.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct S8SandboxLoopRequest {
    pub repo_root: PathBuf,
    pub title: String,
    pub goal: String,
    pub verify_cmd: String,
    /// Maximum refinement rounds (0 defaults to 3; clamped to `1..=5`).
    pub max_rounds: usize,
    /// Optional deterministic/supplied unified diffs for offline or scripted runs.
    /// When empty or exhausted and `use_model` is true, diffs are synthesized/refined
    /// through `EvolutionModel::Proposer` using prior-round error feedback.
    pub candidate_diffs: Vec<String>,
    /// Whether to invoke `EvolutionModel::Proposer` to draft/refine diffs.
    pub use_model: bool,
    /// Explicit verification mode (`FastCheck` vs `SuiteVerification`).
    #[serde(default)]
    pub verification_mode: S8VerificationMode,
    /// Complete list of failing benchmark cases that MUST all pass before entering full regression.
    #[serde(default)]
    pub failure_cases: Vec<BenchmarkCase>,
    /// Immutable reference to the full regression suite verified against a separate parent worktree.
    #[serde(default)]
    pub suite_manifest: Option<BenchmarkSuiteManifest>,
    /// Independent holdout suite required for [`ProposalVerificationTier::Promotable`].
    #[serde(default)]
    pub holdout_suite_manifest: Option<BenchmarkSuiteManifest>,
    /// Expected SHA-256 digest of `suite_manifest` to detect silent suite drift.
    #[serde(default)]
    pub suite_digest_sha256: Option<String>,
    /// Optional relative/absolute artifact path (e.g. built binary) hashed in parent vs candidate
    /// worktrees to detect unchanged/reused artifacts.
    #[serde(default)]
    pub artifact_path: Option<PathBuf>,
}

/// Outcome of a single round inside the isolated worktree sandbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct S8RoundOutcome {
    pub round: usize,
    pub applied_cleanly: bool,
    pub verify_exit_code: Option<i32>,
    pub verify_passed: bool,
    pub error_summary: String,
    pub diff_sha256: String,
    #[serde(default)]
    pub failed_case_ids: Vec<String>,
    #[serde(default)]
    pub failure_case_results: Vec<BenchmarkCaseExecution>,
    #[serde(default)]
    pub entered_full_regression: bool,
    #[serde(default)]
    pub full_regression_passed: bool,
    #[serde(default)]
    pub holdout_passed: bool,
}

/// Persisted report for an S8 sandbox loop execution (`self/evolution/s8_runs/<run_id>.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct S8SandboxLoopReport {
    pub run_id: String,
    pub verified: bool,
    pub rounds_used: usize,
    pub proposal_id: Option<String>,
    pub live_repo_untouched: bool,
    pub rounds: Vec<S8RoundOutcome>,
    pub negative_entries_recorded: usize,
    #[serde(default)]
    pub verification_mode: S8VerificationMode,
    #[serde(default)]
    pub verification_evidence: Option<ProposalVerificationEvidence>,
}

/// RAII guard guaranteeing the temporary detached worktree is removed on normal exit,
/// error return, future cancellation, or panic.
struct WorktreeGuard {
    repo_root: PathBuf,
    worktree_dir: PathBuf,
    cleaned: bool,
}

impl WorktreeGuard {
    const fn new(repo_root: PathBuf, worktree_dir: PathBuf) -> Self {
        Self {
            repo_root,
            worktree_dir,
            cleaned: false,
        }
    }

    async fn cleanup(mut self) {
        let wt_str = self.worktree_dir.to_string_lossy().into_owned();
        if let Err(err) = run_git_checked(&self.repo_root, &["worktree", "remove", "--force", &wt_str]).await {
            tracing::warn!(
                worktree = %self.worktree_dir.display(),
                error = %err,
                "detached worktree removal via repository command failed; falling back to directory cleanup"
            );
        }
        let _ = run_git_checked(&self.repo_root, &["worktree", "prune"]).await;
        if self.worktree_dir.exists() {
            if let Err(err) = fs::remove_dir_all(&self.worktree_dir) {
                tracing::warn!(
                    worktree = %self.worktree_dir.display(),
                    error = %err,
                    "failed removing residual sandbox worktree directory"
                );
            }
        }
        self.cleaned = true;
    }
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        // Best-effort synchronous cleanup when the future is cancelled or panics
        // before `cleanup().await` runs.
        if let Some(admin_dir) = resolve_worktree_admin_dir(&self.repo_root, &self.worktree_dir) {
            let _ = fs::remove_dir_all(admin_dir);
        }
        if self.worktree_dir.exists() {
            let _ = fs::remove_dir_all(&self.worktree_dir);
        }
        self.cleaned = true;
    }
}

fn resolve_worktree_admin_dir(repo_root: &Path, worktree_dir: &Path) -> Option<PathBuf> {
    let dot_git = worktree_dir.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let content = fs::read_to_string(&dot_git).ok()?;
    let target = content.lines().next()?.strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let candidate = if Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else {
        worktree_dir.join(target)
    };
    let canonical_admin = fs::canonicalize(&candidate).ok()?;
    let expected_parent = fs::canonicalize(repo_root.join(".git").join("worktrees")).ok()?;
    if canonical_admin.starts_with(&expected_parent) && canonical_admin != expected_parent {
        Some(canonical_admin)
    } else {
        None
    }
}

/// Directory storing persisted S8 sandbox loop reports.
#[must_use]
pub fn s8_runs_dir(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("evolution").join("s8_runs")
}

fn s8_worktrees_dir(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("evolution").join("s8_worktrees")
}

const fn resolve_effective_mode(request: &S8SandboxLoopRequest) -> S8VerificationMode {
    if !request.failure_cases.is_empty() || request.suite_manifest.is_some() {
        S8VerificationMode::SuiteVerification
    } else {
        S8VerificationMode::FastCheck
    }
}

/// Execute the S8 multi-round isolated-worktree verification loop.
pub async fn run_s8_sandbox_loop(config: &Config, request: &S8SandboxLoopRequest) -> Result<S8SandboxLoopReport> {
    if request.title.trim().is_empty() {
        bail!("S8 sandbox loop `--title` must not be empty");
    }
    if request.goal.trim().is_empty() {
        bail!("S8 sandbox loop `--goal` must not be empty");
    }
    if request.verify_cmd.trim().is_empty() && request.failure_cases.is_empty() && request.suite_manifest.is_none() {
        bail!("S8 sandbox loop requires `--verify-cmd`, `failure_cases`, or `suite_manifest`");
    }
    if request.candidate_diffs.is_empty() && !request.use_model {
        bail!("S8 sandbox loop requires at least one `--diff-file` or `--use-model`");
    }

    let security_policy = crate::runtime::bootstrap::build_security_policy(config);
    if let Err(reason) = SideEffectGate::new(security_policy.as_ref()).authorize_resource_operation(
        "self_system",
        "s8_sandbox_loop",
        ResourceRiskLevel::High,
        None,
    ) {
        bail!("S8 sandbox loop blocked by autonomy SideEffectGate: {reason}");
    }

    let resolved_repo = fs::canonicalize(&request.repo_root)
        .with_context(|| format!("failed resolving repo root {}", request.repo_root.display()))?;
    if !resolved_repo.is_dir() {
        bail!("repo root {} is not a directory", resolved_repo.display());
    }

    let effective_mode = resolve_effective_mode(request);
    let max_rounds = if request.max_rounds == 0 {
        DEFAULT_MAX_ROUNDS
    } else {
        request.max_rounds.clamp(MIN_ROUNDS, MAX_ROUNDS)
    };

    let head_before = run_git_checked(&resolved_repo, &["rev-parse", "HEAD"])
        .await
        .context("failed reading live repository HEAD before sandbox loop")?;
    let status_before = run_git_checked(&resolved_repo, &["status", "--porcelain"])
        .await
        .context("failed reading live repository status before sandbox loop")?;

    let run_id = format!("s8loop-{}", Uuid::new_v4().simple());
    let worktrees_parent = s8_worktrees_dir(&config.workspace_dir);
    write_private_dir(&worktrees_parent)?;

    let worktree_dir = worktrees_parent.join(&run_id);
    let wt_str = worktree_dir.to_string_lossy().into_owned();
    run_git_checked(&resolved_repo, &["worktree", "add", "--detach", &wt_str])
        .await
        .with_context(|| format!("failed creating isolated worktree at {}", worktree_dir.display()))?;
    let candidate_guard = WorktreeGuard::new(resolved_repo.clone(), worktree_dir.clone());

    let parent_worktree_dir = worktrees_parent.join(format!("{run_id}-parent"));
    let parent_guard = if effective_mode == S8VerificationMode::SuiteVerification || request.artifact_path.is_some() {
        let p_str = parent_worktree_dir.to_string_lossy().into_owned();
        run_git_checked(&resolved_repo, &["worktree", "add", "--detach", &p_str])
            .await
            .with_context(|| {
                format!(
                    "failed creating isolated parent worktree at {}",
                    parent_worktree_dir.display()
                )
            })?;
        Some(WorktreeGuard::new(resolved_repo.clone(), parent_worktree_dir.clone()))
    } else {
        None
    };

    let parent_eval_root = if parent_guard.is_some() {
        parent_worktree_dir.as_path()
    } else {
        worktree_dir.as_path()
    };

    let parent_baseline =
        evaluate_parent_baseline(request, effective_mode, &resolved_repo, parent_eval_root, &head_before).await;

    let rounds_result = match parent_baseline {
        Ok(baseline) => {
            execute_sandbox_rounds(
                config,
                request,
                effective_mode,
                &resolved_repo,
                &worktrees_parent,
                &worktree_dir,
                &run_id,
                max_rounds,
                &head_before,
                &status_before,
                &baseline,
            )
            .await
        }
        Err(err) => Err(err),
    };

    candidate_guard.cleanup().await;
    if let Some(guard) = parent_guard {
        guard.cleanup().await;
    }

    let mut execution = rounds_result?;

    let head_after = run_git_checked(&resolved_repo, &["rev-parse", "HEAD"])
        .await
        .context("failed reading live repository HEAD after sandbox loop")?;
    let status_after = run_git_checked(&resolved_repo, &["status", "--porcelain"])
        .await
        .context("failed reading live repository status after sandbox loop")?;
    let live_repo_untouched = head_before == head_after && status_before == status_after;

    if let Some(ref mut evidence) = execution.verification_evidence {
        evidence.original_repo_clean = live_repo_untouched;
        if !live_repo_untouched {
            evidence.promotable = false;
            evidence.tier = ProposalVerificationTier::DraftOnly;
            push_unique(&mut evidence.promotion_block_reasons, "original_repo_dirty");
            execution.verified = false;
        }
    }

    let report = S8SandboxLoopReport {
        run_id: run_id.clone(),
        verified: execution.verified,
        rounds_used: execution.rounds.len(),
        proposal_id: execution.proposal_id,
        live_repo_untouched,
        rounds: execution.rounds,
        negative_entries_recorded: execution.negative_entries_recorded,
        verification_mode: effective_mode,
        verification_evidence: execution.verification_evidence,
    };

    persist_loop_report(&config.workspace_dir, &report)?;
    Ok(report)
}

struct ParentBaseline {
    parent_commit: String,
    parent_artifact_digest: String,
    suite_outcomes: BTreeMap<String, BenchmarkCaseExecution>,
    holdout_outcomes: BTreeMap<String, BenchmarkCaseExecution>,
}

async fn evaluate_parent_baseline(
    request: &S8SandboxLoopRequest,
    effective_mode: S8VerificationMode,
    resolved_repo: &Path,
    parent_worktree: &Path,
    parent_commit: &str,
) -> Result<ParentBaseline> {
    let mut suite_outcomes = BTreeMap::new();
    let mut holdout_outcomes = BTreeMap::new();

    if effective_mode == S8VerificationMode::SuiteVerification {
        if let Some(ref suite) = request.suite_manifest
            && validate_benchmark_suite(suite).is_ok()
        {
            for case in &suite.cases {
                let exec = run_case_in_worktree(case, parent_worktree, resolved_repo).await;
                suite_outcomes.insert(case.id.clone(), exec);
            }
        }
        if let Some(ref holdout) = request.holdout_suite_manifest
            && validate_benchmark_suite(holdout).is_ok()
        {
            for case in &holdout.cases {
                let exec = run_case_in_worktree(case, parent_worktree, resolved_repo).await;
                holdout_outcomes.insert(case.id.clone(), exec);
            }
        }
    }

    let parent_artifact_digest = if let Some(ref artifact_path) = request.artifact_path {
        compute_artifact_file_digest(parent_worktree, resolved_repo, artifact_path)
    } else {
        compute_worktree_digest(parent_worktree).await?
    };

    Ok(ParentBaseline {
        parent_commit: parent_commit.to_string(),
        parent_artifact_digest,
        suite_outcomes,
        holdout_outcomes,
    })
}

struct LoopExecutionResult {
    verified: bool,
    proposal_id: Option<String>,
    rounds: Vec<S8RoundOutcome>,
    negative_entries_recorded: usize,
    verification_evidence: Option<ProposalVerificationEvidence>,
}

#[allow(clippy::too_many_arguments)]
async fn execute_sandbox_rounds(
    config: &Config,
    request: &S8SandboxLoopRequest,
    effective_mode: S8VerificationMode,
    resolved_repo: &Path,
    scratch_parent: &Path,
    worktree_dir: &Path,
    run_id: &str,
    max_rounds: usize,
    head_before: &str,
    status_before: &str,
    parent_baseline: &ParentBaseline,
) -> Result<LoopExecutionResult> {
    let mut rounds = Vec::with_capacity(max_rounds);
    let mut verified = false;
    let mut proposal_id = None;
    let mut negative_entries_recorded = 0usize;
    let mut last_error = String::new();
    let mut last_diff: Option<String> = None;
    let mut latest_evidence: Option<ProposalVerificationEvidence> = None;

    for round in 1..=max_rounds {
        let candidate_diff = if let Some(supplied) = request.candidate_diffs.get(round - 1) {
            supplied.clone()
        } else if request.use_model {
            synthesize_round_diff(config, request, worktree_dir, round, &last_error, last_diff.as_deref()).await?
        } else {
            break;
        };

        let diff_sha256 = hex::encode(Sha256::digest(candidate_diff.as_bytes()));
        let short_sha: String = diff_sha256.chars().take(12).collect();

        // Reset isolated candidate worktree cleanly before every round.
        run_git_checked(worktree_dir, &["checkout", "--", "."])
            .await
            .context("failed resetting isolated worktree tracked files")?;
        run_git_checked(worktree_dir, &["clean", "-fd"])
            .await
            .context("failed cleaning isolated worktree untracked files")?;

        // Write candidate diff outside the worktree and apply it inside the worktree.
        let temp_patch_path = scratch_parent.join(format!("{run_id}-round-{round}.patch"));
        write_private_file(&temp_patch_path, candidate_diff.as_bytes())?;
        let patch_arg = temp_patch_path.to_string_lossy().into_owned();
        let apply_result = apply_patch_in_worktree(worktree_dir, &patch_arg).await;
        let _ = fs::remove_file(&temp_patch_path);

        if let Err(apply_err) = apply_result {
            let error_summary = bounded_tail(&redact_secrets(&apply_err), MAX_ERROR_TAIL_BYTES);
            if record_negative_result(
                &config.workspace_dir,
                &RecordNegativeResultInput {
                    domain: NegativeDomain::S8CodeProposal,
                    subject: request.title.clone(),
                    hypothesis: format!("{} (round {round}, diff {short_sha})", request.goal),
                    outcome_kind: NegativeOutcomeKind::DryRunFailed,
                    reason: format!("sandbox patch apply failed: {error_summary}"),
                },
            )
            .is_ok()
            {
                negative_entries_recorded = negative_entries_recorded.saturating_add(1);
            }

            rounds.push(S8RoundOutcome {
                round,
                applied_cleanly: false,
                verify_exit_code: None,
                verify_passed: false,
                error_summary: error_summary.clone(),
                diff_sha256: diff_sha256.clone(),
                failed_case_ids: Vec::new(),
                failure_case_results: Vec::new(),
                entered_full_regression: false,
                full_regression_passed: false,
                holdout_passed: false,
            });
            latest_evidence = Some(ProposalVerificationEvidence {
                tier: ProposalVerificationTier::DraftOnly,
                promotable: false,
                promotion_block_reasons: vec!["patch_apply_failed".to_string()],
                parent_commit: parent_baseline.parent_commit.clone(),
                patch_sha256: diff_sha256,
                parent_artifact_digest: parent_baseline.parent_artifact_digest.clone(),
                candidate_artifact_digest: parent_baseline.parent_artifact_digest.clone(),
                original_failures_reverified: false,
                full_regression_passed: false,
                holdout_passed: false,
                per_case_diff: Vec::new(),
                original_repo_clean: true,
            });
            last_error = error_summary;
            last_diff = Some(candidate_diff);
            continue;
        }

        let candidate_tree_digest = compute_worktree_digest(worktree_dir).await?;

        if effective_mode == S8VerificationMode::FastCheck {
            let verify_outcome = run_verify_command(worktree_dir, &request.verify_cmd).await;
            let candidate_artifact_digest = request
                .artifact_path
                .as_ref()
                .map_or(candidate_tree_digest, |artifact_path| {
                    compute_artifact_file_digest(worktree_dir, resolved_repo, artifact_path)
                });
            let repo_clean = is_live_repo_clean(resolved_repo, head_before, status_before).await;
            let mut block_reasons = vec!["fast_check_only_cannot_promote".to_string()];
            if candidate_artifact_digest == "missing" {
                push_unique(&mut block_reasons, "candidate_artifact_missing");
            } else if candidate_artifact_digest == parent_baseline.parent_artifact_digest {
                push_unique(&mut block_reasons, "candidate_artifact_unchanged");
            }
            if !repo_clean {
                push_unique(&mut block_reasons, "original_repo_dirty");
            }

            let evidence = ProposalVerificationEvidence {
                tier: if verify_outcome.passed && repo_clean {
                    ProposalVerificationTier::FastCheckStaged
                } else {
                    ProposalVerificationTier::DraftOnly
                },
                promotable: false,
                promotion_block_reasons: block_reasons,
                parent_commit: parent_baseline.parent_commit.clone(),
                patch_sha256: diff_sha256.clone(),
                parent_artifact_digest: parent_baseline.parent_artifact_digest.clone(),
                candidate_artifact_digest,
                original_failures_reverified: false,
                full_regression_passed: false,
                holdout_passed: false,
                per_case_diff: Vec::new(),
                original_repo_clean: repo_clean,
            };

            if verify_outcome.passed && repo_clean {
                let staged = stage_verified_proposal(
                    config,
                    request,
                    resolved_repo,
                    run_id,
                    round,
                    &candidate_diff,
                    &evidence,
                )
                .await?;
                proposal_id = Some(staged.proposal_id);
                verified = true;
                latest_evidence = Some(evidence);
                rounds.push(S8RoundOutcome {
                    round,
                    applied_cleanly: true,
                    verify_exit_code: verify_outcome.exit_code,
                    verify_passed: true,
                    error_summary: String::new(),
                    diff_sha256,
                    failed_case_ids: Vec::new(),
                    failure_case_results: Vec::new(),
                    entered_full_regression: false,
                    full_regression_passed: false,
                    holdout_passed: false,
                });
                break;
            }

            let error_summary = bounded_tail(&redact_secrets(&verify_outcome.diagnostics), MAX_ERROR_TAIL_BYTES);
            let reason = format!(
                "verify_cmd `{}` failed (exit {:?}): {}",
                request.verify_cmd, verify_outcome.exit_code, error_summary
            );
            if record_negative_result(
                &config.workspace_dir,
                &RecordNegativeResultInput {
                    domain: NegativeDomain::S8CodeProposal,
                    subject: request.title.clone(),
                    hypothesis: format!("{} (round {round}, diff {short_sha})", request.goal),
                    outcome_kind: NegativeOutcomeKind::QaFailed,
                    reason,
                },
            )
            .is_ok()
            {
                negative_entries_recorded = negative_entries_recorded.saturating_add(1);
            }

            latest_evidence = Some(evidence);
            rounds.push(S8RoundOutcome {
                round,
                applied_cleanly: true,
                verify_exit_code: verify_outcome.exit_code,
                verify_passed: false,
                error_summary: error_summary.clone(),
                diff_sha256,
                failed_case_ids: Vec::new(),
                failure_case_results: Vec::new(),
                entered_full_regression: false,
                full_regression_passed: false,
                holdout_passed: false,
            });
            last_error = error_summary;
            last_diff = Some(candidate_diff);
            continue;
        }

        // SuiteVerification mode:
        // 1. Verify ALL failure_cases in order without short-circuiting.
        let mut failure_case_results = Vec::with_capacity(request.failure_cases.len());
        let mut failed_case_ids = Vec::new();
        let mut failure_diag_parts = Vec::new();
        for case in &request.failure_cases {
            let exec = run_case_in_worktree(case, worktree_dir, resolved_repo).await;
            if !exec.passed {
                failed_case_ids.push(case.id.clone());
                failure_diag_parts.push(exec.diagnostics.clone());
            }
            failure_case_results.push(exec);
        }

        if !failed_case_ids.is_empty() {
            let combined_diag = format!(
                "failure_cases failed ({}):\n{}",
                failed_case_ids.join(", "),
                failure_diag_parts.join("\n---\n")
            );
            let error_summary = bounded_tail(&redact_secrets(&combined_diag), MAX_ERROR_TAIL_BYTES);
            if record_negative_result(
                &config.workspace_dir,
                &RecordNegativeResultInput {
                    domain: NegativeDomain::S8CodeProposal,
                    subject: request.title.clone(),
                    hypothesis: format!("{} (round {round}, diff {short_sha})", request.goal),
                    outcome_kind: NegativeOutcomeKind::QaFailed,
                    reason: error_summary.clone(),
                },
            )
            .is_ok()
            {
                negative_entries_recorded = negative_entries_recorded.saturating_add(1);
            }

            let candidate_artifact_digest = request
                .artifact_path
                .as_ref()
                .map_or(candidate_tree_digest, |artifact_path| {
                    compute_artifact_file_digest(worktree_dir, resolved_repo, artifact_path)
                });
            let repo_clean = is_live_repo_clean(resolved_repo, head_before, status_before).await;
            let first_exit = failure_case_results
                .iter()
                .find(|r| !r.passed)
                .and_then(|r| r.exit_code);
            let mut block_reasons = vec!["failure_cases_failed".to_string()];
            if failure_case_results.iter().any(|r| r.timed_out) {
                push_unique(&mut block_reasons, "failure_case_timeout");
            }
            if !repo_clean {
                push_unique(&mut block_reasons, "original_repo_dirty");
            }

            latest_evidence = Some(ProposalVerificationEvidence {
                tier: ProposalVerificationTier::DraftOnly,
                promotable: false,
                promotion_block_reasons: block_reasons,
                parent_commit: parent_baseline.parent_commit.clone(),
                patch_sha256: diff_sha256.clone(),
                parent_artifact_digest: parent_baseline.parent_artifact_digest.clone(),
                candidate_artifact_digest,
                original_failures_reverified: false,
                full_regression_passed: false,
                holdout_passed: false,
                per_case_diff: Vec::new(),
                original_repo_clean: repo_clean,
            });
            rounds.push(S8RoundOutcome {
                round,
                applied_cleanly: true,
                verify_exit_code: first_exit,
                verify_passed: false,
                error_summary: error_summary.clone(),
                diff_sha256,
                failed_case_ids,
                failure_case_results,
                entered_full_regression: false,
                full_regression_passed: false,
                holdout_passed: false,
            });
            last_error = error_summary;
            last_diff = Some(candidate_diff);
            continue;
        }

        // 2. All failure_cases passed — enter full regression & holdout verification!
        let suite_eval = evaluate_candidate_suites(
            request,
            resolved_repo,
            worktree_dir,
            parent_baseline,
            &candidate_tree_digest,
            &diff_sha256,
            head_before,
            status_before,
        )
        .await;

        let should_stage = matches!(
            suite_eval.evidence.tier,
            ProposalVerificationTier::Promotable | ProposalVerificationTier::RegressionVerified
        );

        if should_stage {
            let staged = stage_verified_proposal(
                config,
                request,
                resolved_repo,
                run_id,
                round,
                &candidate_diff,
                &suite_eval.evidence,
            )
            .await?;
            proposal_id = Some(staged.proposal_id);
            verified = true;
            rounds.push(S8RoundOutcome {
                round,
                applied_cleanly: true,
                verify_exit_code: Some(0),
                verify_passed: true,
                error_summary: String::new(),
                diff_sha256,
                failed_case_ids: Vec::new(),
                failure_case_results,
                entered_full_regression: true,
                full_regression_passed: suite_eval.evidence.full_regression_passed,
                holdout_passed: suite_eval.evidence.holdout_passed,
            });
            latest_evidence = Some(suite_eval.evidence);
            break;
        }

        let error_summary = bounded_tail(&redact_secrets(&suite_eval.diagnostics), MAX_ERROR_TAIL_BYTES);
        if record_negative_result(
            &config.workspace_dir,
            &RecordNegativeResultInput {
                domain: NegativeDomain::S8CodeProposal,
                subject: request.title.clone(),
                hypothesis: format!("{} (round {round}, diff {short_sha})", request.goal),
                outcome_kind: NegativeOutcomeKind::QaFailed,
                reason: error_summary.clone(),
            },
        )
        .is_ok()
        {
            negative_entries_recorded = negative_entries_recorded.saturating_add(1);
        }

        rounds.push(S8RoundOutcome {
            round,
            applied_cleanly: true,
            verify_exit_code: suite_eval.first_failure_exit_code,
            verify_passed: false,
            error_summary: error_summary.clone(),
            diff_sha256,
            failed_case_ids: suite_eval.failed_case_ids,
            failure_case_results,
            entered_full_regression: true,
            full_regression_passed: suite_eval.evidence.full_regression_passed,
            holdout_passed: suite_eval.evidence.holdout_passed,
        });
        latest_evidence = Some(suite_eval.evidence);
        last_error = error_summary;
        last_diff = Some(candidate_diff);
    }

    Ok(LoopExecutionResult {
        verified,
        proposal_id,
        rounds,
        negative_entries_recorded,
        verification_evidence: latest_evidence,
    })
}

struct CandidateSuiteEvaluation {
    evidence: ProposalVerificationEvidence,
    failed_case_ids: Vec<String>,
    first_failure_exit_code: Option<i32>,
    diagnostics: String,
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_candidate_suites(
    request: &S8SandboxLoopRequest,
    resolved_repo: &Path,
    worktree_dir: &Path,
    parent_baseline: &ParentBaseline,
    candidate_tree_digest: &str,
    diff_sha256: &str,
    head_before: &str,
    status_before: &str,
) -> CandidateSuiteEvaluation {
    let mut block_reasons = Vec::new();
    let mut per_case_diff = Vec::new();
    let mut failed_case_ids = Vec::new();
    let mut diag_parts = Vec::new();
    let mut first_failure_exit_code = None;
    let mut has_timeout = false;
    let mut has_new_regression = false;
    let mut suite_any_improved = false;

    // Full regression suite evaluation.
    let full_regression_passed = match request.suite_manifest {
        None => {
            push_unique(&mut block_reasons, "regression_suite_missing");
            diag_parts.push("regression suite manifest missing".to_string());
            false
        }
        Some(ref suite) => {
            if let Err(err_msg) = validate_benchmark_suite(suite) {
                push_unique(&mut block_reasons, "invalid_regression_suite");
                diag_parts.push(format!("invalid regression suite: {err_msg}"));
                false
            } else if request
                .suite_digest_sha256
                .as_deref()
                .is_some_and(|expected| benchmark_suite_digest(suite) != expected)
            {
                push_unique(&mut block_reasons, "suite_digest_mismatch");
                diag_parts.push("regression suite digest does not match expected suite_digest_sha256".to_string());
                false
            } else {
                let mut all_passed = true;
                for case in &suite.cases {
                    let exec = run_case_in_worktree(case, worktree_dir, resolved_repo).await;
                    let parent_exec = parent_baseline.suite_outcomes.get(&case.id);
                    let comparison = build_case_comparison("regression_suite", case, parent_exec, &exec);
                    if comparison.status == "improved" {
                        suite_any_improved = true;
                    }
                    if comparison.status == "regressed" {
                        has_new_regression = true;
                        push_unique(&mut block_reasons, "regression_suite_new_regression");
                    }
                    if exec.timed_out {
                        has_timeout = true;
                        push_unique(&mut block_reasons, "regression_suite_timeout");
                    }
                    if !exec.passed {
                        all_passed = false;
                        if first_failure_exit_code.is_none() {
                            first_failure_exit_code = exec.exit_code;
                        }
                        failed_case_ids.push(case.id.clone());
                        diag_parts.push(exec.diagnostics);
                    }
                    per_case_diff.push(comparison);
                }
                if !all_passed {
                    push_unique(&mut block_reasons, "regression_suite_failed_cases");
                }
                all_passed
            }
        }
    };

    // Independent holdout suite evaluation (required for Promotable).
    let holdout_passed = if full_regression_passed {
        match request.holdout_suite_manifest {
            None => {
                push_unique(&mut block_reasons, "holdout_suite_missing_or_failed");
                false
            }
            Some(ref holdout) => {
                if let Err(err_msg) = validate_benchmark_suite(holdout) {
                    push_unique(&mut block_reasons, "holdout_suite_missing_or_failed");
                    diag_parts.push(format!("invalid holdout suite: {err_msg}"));
                    false
                } else {
                    let mut all_passed = true;
                    for case in &holdout.cases {
                        let exec = run_case_in_worktree(case, worktree_dir, resolved_repo).await;
                        let parent_exec = parent_baseline.holdout_outcomes.get(&case.id);
                        let comparison = build_case_comparison("holdout_suite", case, parent_exec, &exec);
                        if comparison.status == "regressed" {
                            has_new_regression = true;
                            push_unique(&mut block_reasons, "holdout_suite_new_regression");
                        }
                        if exec.timed_out {
                            has_timeout = true;
                            push_unique(&mut block_reasons, "holdout_suite_timeout");
                        }
                        if !exec.passed {
                            all_passed = false;
                            if first_failure_exit_code.is_none() {
                                first_failure_exit_code = exec.exit_code;
                            }
                            failed_case_ids.push(case.id.clone());
                            diag_parts.push(exec.diagnostics);
                        }
                        per_case_diff.push(comparison);
                    }
                    if !all_passed {
                        push_unique(&mut block_reasons, "holdout_suite_missing_or_failed");
                    }
                    all_passed
                }
            }
        }
    } else {
        push_unique(&mut block_reasons, "holdout_suite_missing_or_failed");
        false
    };

    let candidate_artifact_digest = request.artifact_path.as_ref().map_or_else(
        || candidate_tree_digest.to_string(),
        |artifact_path| compute_artifact_file_digest(worktree_dir, resolved_repo, artifact_path),
    );

    let artifact_changed =
        candidate_artifact_digest != "missing" && candidate_artifact_digest != parent_baseline.parent_artifact_digest;
    if candidate_artifact_digest == "missing" {
        push_unique(&mut block_reasons, "candidate_artifact_missing");
        diag_parts.push("candidate artifact missing after verification".to_string());
    } else if !artifact_changed {
        push_unique(&mut block_reasons, "candidate_artifact_unchanged");
        diag_parts.push("candidate artifact/tree digest is identical to parent".to_string());
    }

    let original_failures_reverified = !request.failure_cases.is_empty() || suite_any_improved;
    if !original_failures_reverified {
        push_unique(&mut block_reasons, "original_failures_not_reverified");
    }

    let repo_clean = is_live_repo_clean(resolved_repo, head_before, status_before).await;
    if !repo_clean {
        push_unique(&mut block_reasons, "original_repo_dirty");
        diag_parts.push("live repository modified during sandbox verification".to_string());
    }

    let (tier, promotable) =
        if full_regression_passed && holdout_passed && original_failures_reverified && block_reasons.is_empty() {
            (ProposalVerificationTier::Promotable, true)
        } else if full_regression_passed
            && artifact_changed
            && !has_timeout
            && !has_new_regression
            && repo_clean
            && request.holdout_suite_manifest.is_none()
        {
            (ProposalVerificationTier::RegressionVerified, false)
        } else {
            (ProposalVerificationTier::DraftOnly, false)
        };

    let diagnostics = if diag_parts.is_empty() {
        format!("promotion blocked: {}", block_reasons.join(", "))
    } else {
        diag_parts.join("\n---\n")
    };

    CandidateSuiteEvaluation {
        evidence: ProposalVerificationEvidence {
            tier,
            promotable,
            promotion_block_reasons: block_reasons,
            parent_commit: parent_baseline.parent_commit.clone(),
            patch_sha256: diff_sha256.to_string(),
            parent_artifact_digest: parent_baseline.parent_artifact_digest.clone(),
            candidate_artifact_digest,
            original_failures_reverified,
            full_regression_passed,
            holdout_passed,
            per_case_diff,
            original_repo_clean: repo_clean,
        },
        failed_case_ids,
        first_failure_exit_code,
        diagnostics,
    }
}

fn build_case_comparison(
    suite_kind: &str,
    case: &BenchmarkCase,
    parent_exec: Option<&BenchmarkCaseExecution>,
    candidate_exec: &BenchmarkCaseExecution,
) -> CaseComparisonEntry {
    let parent_passed = parent_exec.map(|p| p.passed);
    let status = match (parent_passed, candidate_exec.passed) {
        (Some(false), true) => "improved",
        (Some(true), false) => "regressed",
        (Some(true), true) => "still_passing",
        (Some(false), false) => "still_failing",
        (None, true) => "candidate_passed",
        (None, false) => "candidate_failed",
    };
    CaseComparisonEntry {
        suite_kind: suite_kind.to_string(),
        case_id: case.id.clone(),
        case_digest: benchmark_case_digest(case),
        parent_passed,
        candidate_passed: candidate_exec.passed,
        status: status.to_string(),
        parent_exit_code: parent_exec.and_then(|p| p.exit_code),
        candidate_exit_code: candidate_exec.exit_code,
        candidate_timed_out: candidate_exec.timed_out,
    }
}

async fn run_case_in_worktree(
    case: &BenchmarkCase,
    worktree_dir: &Path,
    resolved_repo: &Path,
) -> BenchmarkCaseExecution {
    match resolve_case_workdir(case, worktree_dir, Some(resolved_repo)) {
        Ok(Some(custom_dir)) => execute_benchmark_case_detailed_async(case, &custom_dir).await,
        Ok(None) => execute_benchmark_case_detailed_async(case, worktree_dir).await,
        Err(err_msg) => BenchmarkCaseExecution {
            case_id: case.id.clone(),
            passed: false,
            exit_code: None,
            timed_out: false,
            missing_expected_substring: false,
            diagnostics: err_msg,
        },
    }
}

async fn compute_worktree_digest(worktree_dir: &Path) -> Result<String> {
    let head = run_git_checked(worktree_dir, &["rev-parse", "HEAD"]).await?;
    let diff = run_git_checked(worktree_dir, &["diff", "--no-ext-diff", "--binary", "HEAD"]).await?;
    let untracked_raw = run_git_checked(worktree_dir, &["ls-files", "--others", "--exclude-standard"]).await?;
    let mut untracked: Vec<&str> = untracked_raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    untracked.sort_unstable();

    let mut hasher = Sha256::new();
    hasher.update(b"prx-worktree-digest-v1\0");
    hasher.update(head.as_bytes());
    hasher.update(b"\0");
    hasher.update((diff.len() as u64).to_le_bytes());
    hasher.update(diff.as_bytes());
    hasher.update(b"\0");
    for rel in untracked {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        if let Ok(bytes) = fs::read(worktree_dir.join(rel)) {
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(&bytes);
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

fn compute_artifact_file_digest(worktree_dir: &Path, resolved_repo: &Path, artifact_path: &Path) -> String {
    let target = if artifact_path.is_absolute() {
        artifact_path
            .strip_prefix(resolved_repo)
            .map_or_else(|_| artifact_path.to_path_buf(), |rel| worktree_dir.join(rel))
    } else {
        worktree_dir.join(artifact_path)
    };
    let Ok(bytes) = fs::read(&target) else {
        return "missing".to_string();
    };
    let mut hasher = Sha256::new();
    hasher.update(b"prx-artifact-digest-v1\0");
    hasher.update(&bytes);
    hex::encode(hasher.finalize())
}

async fn is_live_repo_clean(resolved_repo: &Path, head_before: &str, status_before: &str) -> bool {
    let Ok(head_now) = run_git_checked(resolved_repo, &["rev-parse", "HEAD"]).await else {
        return false;
    };
    let Ok(status_now) = run_git_checked(resolved_repo, &["status", "--porcelain"]).await else {
        return false;
    };
    head_now == head_before && status_now == status_before
}

fn push_unique(items: &mut Vec<String>, value: &str) {
    if !items.iter().any(|existing| existing == value) {
        items.push(value.to_string());
    }
}

async fn run_git_checked(repo_dir: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = git_command(GitScope::Repository(repo_dir)).await?;
    cmd.args(args);
    let output = run_managed_output(cmd).await.with_context(|| {
        format!(
            "failed executing repository command {:?} in {}",
            args,
            repo_dir.display()
        )
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        bail!(
            "repository command {:?} exited with {:?}: {}",
            args,
            output.status.code(),
            detail
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

async fn apply_patch_in_worktree(worktree_dir: &Path, patch_path: &str) -> std::result::Result<(), String> {
    if let Err(err) = run_git_checked(worktree_dir, &["apply", "--check", patch_path]).await {
        return Err(format!("{err:#}"));
    }
    if let Err(err) = run_git_checked(worktree_dir, &["apply", patch_path]).await {
        return Err(format!("{err:#}"));
    }
    Ok(())
}

struct VerifyOutcome {
    exit_code: Option<i32>,
    passed: bool,
    diagnostics: String,
}

async fn run_verify_command(worktree_dir: &Path, verify_cmd: &str) -> VerifyOutcome {
    let adapter = ShellProcessAdapter::new(Arc::new(NativeRuntime::new()));
    let req = ShellProcessRequest {
        command: verify_cmd,
        workspace_dir: worktree_dir,
        timeout: Some(VERIFY_CMD_TIMEOUT),
        cancellation: None,
    };
    match adapter.execute_joined_full(req).await {
        Ok(outcome) => {
            let exit_code = outcome.status.code();
            let passed = outcome.status.success();
            let diagnostics = combine_output(&outcome.stdout, &outcome.stderr);
            VerifyOutcome {
                exit_code,
                passed,
                diagnostics,
            }
        }
        Err(err) => VerifyOutcome {
            exit_code: None,
            passed: false,
            diagnostics: format!("verify_cmd execution error: {err}"),
        },
    }
}

fn combine_output(stdout: &str, stderr: &str) -> String {
    match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (true, true) => "(no output)".to_string(),
        (false, true) => stdout.trim().to_string(),
        (true, false) => stderr.trim().to_string(),
        (false, false) => format!("stderr:\n{}\nstdout:\n{}", stderr.trim(), stdout.trim()),
    }
}

/// Render relevant learned lessons (`coding`/`code`/`rust`/`s8`/`global`) and
/// coding-domain negative constraints for an S8 proposer round.
#[must_use]
pub fn render_s8_memory_context(
    workspace_dir: &Path,
    request: &S8SandboxLoopRequest,
) -> (Option<String>, Option<String>) {
    let lesson_block = render_lesson_context(workspace_dir, &["coding", "code", "rust", "s8", "global"], 6, 1600)
        .ok()
        .flatten();

    let mut subject_hints: Vec<&str> = vec![request.title.as_str(), "coding", "code", "rust", "s8"];
    if let Some(ref suite) = request.suite_manifest {
        subject_hints.push(suite.suite_id.as_str());
    }
    for case in &request.failure_cases {
        subject_hints.push(case.id.as_str());
    }
    let negative_block = render_negative_constraints(workspace_dir, NegativeDomain::S8CodeProposal, &subject_hints, 5)
        .ok()
        .flatten();

    (lesson_block, negative_block)
}

async fn synthesize_round_diff(
    config: &Config,
    request: &S8SandboxLoopRequest,
    worktree_dir: &Path,
    round: usize,
    previous_error: &str,
    previous_diff: Option<&str>,
) -> Result<String> {
    let model = EvolutionModel::from_config(config, EvolutionPurpose::Proposer)
        .context("no evolution proposer model is configured; configure a provider or supply `--diff-file <PATH>`")?;

    let tracked = run_git_checked(worktree_dir, &["ls-files"]).await.unwrap_or_default();
    let tracked_files: Vec<&str> = tracked
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(MAX_TRACKED_FILES_LISTED)
        .collect();

    let mut file_context = String::new();
    let mut included = 0usize;
    let combined_hint = format!("{} {} {}", request.title, request.goal, previous_error);
    for rel in &tracked_files {
        if included >= MAX_MODEL_CONTEXT_FILES {
            break;
        }
        let is_mentioned = combined_hint.contains(*rel)
            || Path::new(rel)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|fname| combined_hint.contains(fname));
        if is_mentioned || tracked_files.len() <= MAX_MODEL_CONTEXT_FILES {
            let full = worktree_dir.join(rel);
            if let Ok(raw) = fs::read_to_string(&full) {
                let snippet: String = raw.chars().take(MAX_MODEL_FILE_SNIPPET_BYTES).collect();
                file_context.push_str(&format!("\n### FILE: {rel}\n```\n{snippet}\n```\n"));
                included = included.saturating_add(1);
            }
        }
    }

    let (lesson_block, negative_block) = render_s8_memory_context(&config.workspace_dir, request);

    let system = "You are OpenPRX's S8 sandbox code proposer. Output ONLY a valid unified diff (`--- a/<path>` / `+++ b/<path>` / `@@ ... @@`) that applies cleanly and passes the verification criteria. Never include prose outside the diff.";
    let mut prompt = format!(
        "Round: {round}\nTitle: {}\nGoal: {}\nVerification command: {}\nRepository tracked files:\n{}\n{}",
        request.title,
        request.goal,
        request.verify_cmd,
        tracked_files.join("\n"),
        file_context
    );
    if !request.failure_cases.is_empty() {
        prompt.push_str("\n\nFailing benchmark cases that MUST ALL pass:\n");
        for case in &request.failure_cases {
            prompt.push_str(&format!(
                "- `{}`: cmd=`{}` expected_substring={:?} workdir={:?} timeout_secs={:?}\n",
                case.id, case.command, case.expected_substring, case.workdir, case.timeout_secs
            ));
        }
    }
    if !previous_error.is_empty() {
        prompt.push_str("\n\nPrior round failure diagnostics (fix the root cause):\n");
        prompt.push_str(previous_error);
    }
    if let Some(prev) = previous_diff {
        let excerpt = bounded_tail(prev, MAX_ERROR_TAIL_BYTES);
        prompt.push_str("\n\nPrior round diff (do not repeat unchanged):\n```diff\n");
        prompt.push_str(&excerpt);
        prompt.push_str("\n```");
    }
    if let Some(lessons) = lesson_block {
        prompt.push_str("\n\n");
        prompt.push_str(&lessons);
    }
    if let Some(negatives) = negative_block {
        prompt.push_str("\n\n");
        prompt.push_str(&negatives);
    }

    let tally = Arc::new(TallyCounters::default());
    let reply = if crate::runtime::turn_cleanup::current_tracker().is_some() {
        model
            .complete(system, &prompt, tally)
            .await
            .map_err(|err| anyhow::anyhow!("S8 sandbox proposer call failed: {err:?}"))?
    } else {
        let cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())
            .context("failed opening turn cleanup scope for S8 sandbox proposer")?;
        cleanup
            .run(async {
                model
                    .complete(system, &prompt, tally)
                    .await
                    .map_err(|err| anyhow::anyhow!("S8 sandbox proposer call failed: {err:?}"))
            })
            .await?
    };

    Ok(strip_diff_fences(&reply.text))
}

async fn stage_verified_proposal(
    config: &Config,
    request: &S8SandboxLoopRequest,
    resolved_repo: &Path,
    run_id: &str,
    round: usize,
    verified_diff: &str,
    verification_evidence: &ProposalVerificationEvidence,
) -> Result<CodeProposalRecord> {
    let target_files = extract_diff_paths(verified_diff);
    let mut evidence = vec![
        format!("s8_sandbox_loop:{run_id}:round:{round}"),
        format!("verify_cmd:{}", request.verify_cmd),
        format!("verification_tier:{}", verification_evidence.tier.as_str()),
        format!("promotable:{}", verification_evidence.promotable),
        format!("parent_commit:{}", verification_evidence.parent_commit),
        format!(
            "parent_artifact_digest:{}",
            verification_evidence.parent_artifact_digest
        ),
        format!(
            "candidate_artifact_digest:{}",
            verification_evidence.candidate_artifact_digest
        ),
    ];
    for reason in &verification_evidence.promotion_block_reasons {
        evidence.push(format!("promotion_block_reason:{reason}"));
    }

    let all_existing = !target_files.is_empty() && target_files.iter().all(|rel| resolved_repo.join(rel).is_file());

    if all_existing {
        let proposal_req = CodeProposalRequest {
            title: request.title.clone(),
            hypothesis: request.goal.clone(),
            target_files: target_files.clone(),
            evidence: evidence.clone(),
            repo_root: resolved_repo.to_path_buf(),
            patch_override: Some(verified_diff.to_string()),
        };
        if let Ok(record) = create_code_proposal(config, &proposal_req).await {
            persist_proposal_verification_evidence(&config.workspace_dir, &record, verification_evidence)?;
            return Ok(record);
        }
    }

    // Fallback staging when a verified sandbox diff creates/deletes files outside
    // `code_proposals`'s existing-file-only in-memory verifier.
    let proposal_id = format!("s8-{}", Uuid::new_v4().simple());
    let proposal_dir = config
        .workspace_dir
        .join("self")
        .join("evolve")
        .join("proposals")
        .join(&proposal_id);
    let patch_path = proposal_dir.join("candidate.patch");
    let pr_draft_path = proposal_dir.join("PR_DRAFT.md");
    let record_path = proposal_dir.join("proposal.json");
    let patch_sha256 = hex::encode(Sha256::digest(verified_diff.as_bytes()));
    let hunk_count = verified_diff.lines().filter(|line| line.starts_with("@@ ")).count();

    let record = CodeProposalRecord {
        schema_version: 1,
        proposal_id,
        created_at: Utc::now().to_rfc3339(),
        title: request.title.trim().to_string(),
        hypothesis: request.goal.trim().to_string(),
        status: CodeProposalStatus::PendingHumanReview,
        repo_root: resolved_repo.display().to_string(),
        target_files: target_files.clone(),
        touched_files: target_files,
        evidence,
        patch_sha256,
        patch_path: patch_path.display().to_string(),
        pr_draft_path: pr_draft_path.display().to_string(),
        used_evolution_model: request.use_model,
        verification: CodeProposalVerification {
            diff_files_count: 1.max(verified_diff.lines().filter(|line| line.starts_with("+++ ")).count()),
            diff_hunks_count: hunk_count,
            dry_run_applies_cleanly: true,
            live_repo_untouched: verification_evidence.original_repo_clean,
        },
    };

    let pr_draft = format!(
        "# S8 Sandbox Proposal: {}\n\n- **Proposal ID**: `{}`\n- **Status**: `{}`\n- **Verification Tier**: `{}`\n- **Promotable**: `{}`\n- **Sandbox Run**: `{run_id}` (round {round})\n- **Verification Command**: `{}`\n\n## Goal\n\n{}\n\n## Candidate Patch\n\n```diff\n{}\n```\n",
        record.title,
        record.proposal_id,
        record.status.as_str(),
        verification_evidence.tier.as_str(),
        verification_evidence.promotable,
        request.verify_cmd,
        record.hypothesis,
        verified_diff.trim_end(),
    );
    let record_bytes = serde_json::to_vec_pretty(&record)?;
    write_private_dir(&proposal_dir)?;
    write_private_file(&patch_path, verified_diff.as_bytes())?;
    write_private_file(&pr_draft_path, pr_draft.as_bytes())?;
    write_private_file(&record_path, &record_bytes)?;
    persist_proposal_verification_evidence(&config.workspace_dir, &record, verification_evidence)?;
    Ok(record)
}

fn persist_proposal_verification_evidence(
    workspace_dir: &Path,
    record: &CodeProposalRecord,
    evidence: &ProposalVerificationEvidence,
) -> Result<()> {
    let proposal_dir = workspace_dir
        .join("self")
        .join("evolve")
        .join("proposals")
        .join(&record.proposal_id);
    let evidence_path = proposal_dir.join("verification_evidence.json");
    let bytes = serde_json::to_vec_pretty(evidence).context("failed serializing proposal verification evidence")?;
    write_private_file(&evidence_path, &bytes)?;

    let pr_draft_path = PathBuf::from(&record.pr_draft_path);
    if let Ok(mut draft) = fs::read_to_string(&pr_draft_path) {
        draft.push_str("\n## Verification Evidence\n\n");
        draft.push_str(&format!("- **Tier**: `{}`\n", evidence.tier.as_str()));
        draft.push_str(&format!("- **Promotable**: `{}`\n", evidence.promotable));
        draft.push_str(&format!("- **Parent Commit**: `{}`\n", evidence.parent_commit));
        draft.push_str(&format!("- **Patch SHA-256**: `{}`\n", evidence.patch_sha256));
        draft.push_str(&format!(
            "- **Parent Artifact Digest**: `{}`\n",
            evidence.parent_artifact_digest
        ));
        draft.push_str(&format!(
            "- **Candidate Artifact Digest**: `{}`\n",
            evidence.candidate_artifact_digest
        ));
        draft.push_str(&format!(
            "- **Original Failures Reverified**: `{}`\n",
            evidence.original_failures_reverified
        ));
        draft.push_str(&format!(
            "- **Full Regression Passed**: `{}`\n",
            evidence.full_regression_passed
        ));
        draft.push_str(&format!("- **Holdout Passed**: `{}`\n", evidence.holdout_passed));
        if !evidence.promotion_block_reasons.is_empty() {
            draft.push_str(&format!(
                "- **Promotion Block Reasons**: `{}`\n",
                evidence.promotion_block_reasons.join(", ")
            ));
        }
        write_private_file(&pr_draft_path, draft.as_bytes())?;
    }
    Ok(())
}

fn extract_diff_paths(patch: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut paths = Vec::new();
    for line in patch.lines() {
        let raw = if let Some(rest) = line.strip_prefix("+++ ") {
            rest
        } else if let Some(rest) = line.strip_prefix("--- ") {
            rest
        } else {
            continue;
        };
        let header = raw.split('\t').next().unwrap_or(raw).trim();
        if header == "/dev/null" {
            continue;
        }
        if let Some(norm) = normalize_rel_path(header)
            && seen.insert(norm.clone())
        {
            paths.push(norm);
        }
    }
    paths
}

fn normalize_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches("a/")
        .trim_start_matches("b/")
        .trim_start_matches("./");
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() {
                    return None;
                }
                parts.push(s.into_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() { None } else { Some(parts.join("/")) }
}

fn strip_diff_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .find('\n')
            .map_or(rest, |idx| rest.get(idx + 1..).unwrap_or_default());
        if let Some(end) = after_lang.rfind("```") {
            return after_lang.get(..end).unwrap_or(after_lang).trim().to_string();
        }
    }
    trimmed.to_string()
}

fn bounded_tail(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let target_start = text.len().saturating_sub(max_bytes);
    let start = text
        .char_indices()
        .map(|(idx, _)| idx)
        .find(|&idx| idx >= target_start)
        .unwrap_or(text.len());
    text.get(start..).unwrap_or_default().to_string()
}

fn persist_loop_report(workspace_dir: &Path, report: &S8SandboxLoopReport) -> Result<PathBuf> {
    let dir = s8_runs_dir(workspace_dir);
    write_private_dir(&dir)?;
    let path = dir.join(format!("{}.json", report.run_id));
    let bytes = serde_json::to_vec_pretty(report).context("failed serializing S8 sandbox loop report")?;
    write_private_file(&path, &bytes)?;
    Ok(path)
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
    use crate::security::AutonomyLevel;
    use crate::self_system::evolution::code_proposals::read_code_proposal;
    use crate::self_system::evolution::negative_ledger::list_negative_results;
    use std::process::Command;
    use tempfile::TempDir;

    fn run_test_git(repo: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .expect("test: execute git command");
        assert!(
            output.status.success(),
            "test: git {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn init_temp_repo() -> (TempDir, TempDir, Config) {
        let ws_tmp = TempDir::new().expect("test: workspace tempdir");
        let repo_tmp = TempDir::new().expect("test: repo tempdir");
        run_test_git(repo_tmp.path(), &["init", "-q"]);
        run_test_git(repo_tmp.path(), &["config", "user.name", "PRXOperator"]);
        run_test_git(repo_tmp.path(), &["config", "user.email", "prx@example.com"]);
        fs::write(repo_tmp.path().join("value.txt"), "initial\n").expect("test: write initial file");
        run_test_git(repo_tmp.path(), &["add", "value.txt"]);
        run_test_git(repo_tmp.path(), &["commit", "-q", "-m", "chore: initial fixture"]);

        let mut config = Config::default();
        config.workspace_dir = ws_tmp.path().to_path_buf();
        config.autonomy.level = AutonomyLevel::Full;
        (ws_tmp, repo_tmp, config)
    }

    #[tokio::test]
    async fn two_round_sandbox_loop_recovers_from_verify_failure_and_keeps_live_repo_untouched() {
        let (_ws, repo, config) = init_temp_repo();

        let broken_diff = "\
--- a/value.txt
+++ b/value.txt
@@ -1 +1 @@
-initial
+broken
";
        let fixed_diff = "\
--- a/value.txt
+++ b/value.txt
@@ -1 +1 @@
-initial
+ok
";

        let request = S8SandboxLoopRequest {
            repo_root: repo.path().to_path_buf(),
            title: "Fix value fixture".to_string(),
            goal: "Ensure value.txt contains ok".to_string(),
            verify_cmd: "grep -qx ok value.txt".to_string(),
            max_rounds: 3,
            candidate_diffs: vec![broken_diff.to_string(), fixed_diff.to_string()],
            use_model: false,
            ..S8SandboxLoopRequest::default()
        };

        let report = run_s8_sandbox_loop(&config, &request)
            .await
            .expect("test: sandbox loop completes");

        assert!(report.verified, "test: round 2 should pass verification");
        assert_eq!(report.verification_mode, S8VerificationMode::FastCheck);
        let ev = report
            .verification_evidence
            .as_ref()
            .expect("test: verification evidence");
        assert_eq!(ev.tier, ProposalVerificationTier::FastCheckStaged);
        assert!(!ev.promotable, "test: fast check alone cannot promote");
        assert!(
            ev.promotion_block_reasons
                .iter()
                .any(|r| r == "fast_check_only_cannot_promote")
        );
        assert_eq!(report.rounds_used, 2, "test: should finish in 2 rounds");
        assert!(report.live_repo_untouched, "test: live repo must remain untouched");
        assert_eq!(report.negative_entries_recorded, 1, "test: round 1 failure recorded");

        let round1 = report.rounds.first().expect("test: round 1 outcome");
        assert!(round1.applied_cleanly, "test: round 1 diff applied cleanly");
        assert!(!round1.verify_passed, "test: round 1 verify failed");
        assert_eq!(round1.verify_exit_code, Some(1));

        let round2 = report.rounds.get(1).expect("test: round 2 outcome");
        assert!(round2.applied_cleanly, "test: round 2 diff applied cleanly");
        assert!(round2.verify_passed, "test: round 2 verify passed");
        assert_eq!(round2.verify_exit_code, Some(0));

        // Staged proposal exists and holds the verified diff.
        let proposal_id = report.proposal_id.as_deref().expect("test: staged proposal id");
        let (proposal, patch) =
            read_code_proposal(&config.workspace_dir, proposal_id).expect("test: read staged proposal");
        assert_eq!(proposal.status, CodeProposalStatus::PendingHumanReview);
        assert_eq!(patch, fixed_diff);

        // Negative-result ledger recorded the round 1 failure.
        let negatives = list_negative_results(&config.workspace_dir, Some(NegativeDomain::S8CodeProposal), None, 10)
            .expect("test: list negative results");
        assert_eq!(negatives.len(), 1);
        assert_eq!(
            negatives.first().expect("test: negative entry").outcome_kind,
            NegativeOutcomeKind::QaFailed
        );

        // Live repo content is completely untouched.
        let live_content = fs::read_to_string(repo.path().join("value.txt")).expect("test: read live value.txt");
        assert_eq!(live_content, "initial\n");

        // Isolated worktree was cleaned up and persisted report exists.
        assert!(
            !s8_worktrees_dir(&config.workspace_dir).join(&report.run_id).exists(),
            "test: isolated worktree directory must be cleaned up"
        );
        assert!(
            s8_runs_dir(&config.workspace_dir)
                .join(format!("{}.json", report.run_id))
                .is_file(),
            "test: persisted S8 run report must exist"
        );
    }

    #[tokio::test]
    async fn sandbox_loop_records_apply_failure_and_recovers_in_next_round() {
        let (_ws, repo, config) = init_temp_repo();

        let bad_context_diff = "\
--- a/value.txt
+++ b/value.txt
@@ -1 +1 @@
-nonexistent_line
+ok
";
        let good_diff = "\
--- a/value.txt
+++ b/value.txt
@@ -1 +1 @@
-initial
+ok
";

        let request = S8SandboxLoopRequest {
            repo_root: repo.path().to_path_buf(),
            title: "Recover from bad hunk context".to_string(),
            goal: "Update value.txt to ok".to_string(),
            verify_cmd: "grep -qx ok value.txt".to_string(),
            max_rounds: 3,
            candidate_diffs: vec![bad_context_diff.to_string(), good_diff.to_string()],
            use_model: false,
            ..S8SandboxLoopRequest::default()
        };

        let report = run_s8_sandbox_loop(&config, &request)
            .await
            .expect("test: sandbox loop recovers from apply failure");

        assert!(report.verified);
        assert_eq!(report.rounds_used, 2);
        assert_eq!(report.negative_entries_recorded, 1);
        let r1 = report.rounds.first().expect("test: round 1");
        assert!(!r1.applied_cleanly);
        assert_eq!(r1.verify_exit_code, None);
        assert_ne!(r1.error_summary.trim(), "");
        assert!(report.live_repo_untouched);
        assert!(!s8_worktrees_dir(&config.workspace_dir).join(&report.run_id).exists());
    }
}
