//! S8 Closed-Loop Multi-Round Isolated-Worktree Sandbox Development Loop.
//!
//! Runs candidate unified diffs inside a detached, disposable Git worktree under
//! `<workspace>/self/evolution/s8_worktrees/<run_id>`, validates each round with an
//! operator-supplied verification command (`verify_cmd`), records every failed apply or
//! failed verification into the Negative-Result Ledger, feeds bounded error diagnostics
//! into subsequent refinement rounds, and stages a human-reviewable S8
//! [`CodeProposalRecord`] once verification succeeds — while guaranteeing the live
//! repository remains completely untouched and the temporary worktree is always removed.

use std::collections::BTreeSet;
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

/// Request configuring an S8 closed-loop isolated-worktree verification run.
#[derive(Clone, Debug)]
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

/// Execute the S8 multi-round isolated-worktree verification loop.
pub async fn run_s8_sandbox_loop(config: &Config, request: &S8SandboxLoopRequest) -> Result<S8SandboxLoopReport> {
    if request.title.trim().is_empty() {
        bail!("S8 sandbox loop `--title` must not be empty");
    }
    if request.goal.trim().is_empty() {
        bail!("S8 sandbox loop `--goal` must not be empty");
    }
    if request.verify_cmd.trim().is_empty() {
        bail!("S8 sandbox loop `--verify-cmd` must not be empty");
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
    let guard = WorktreeGuard::new(resolved_repo.clone(), worktree_dir.clone());

    let rounds_result = execute_sandbox_rounds(
        config,
        request,
        &resolved_repo,
        &worktrees_parent,
        &worktree_dir,
        &run_id,
        max_rounds,
    )
    .await;

    guard.cleanup().await;
    let execution = rounds_result?;

    let head_after = run_git_checked(&resolved_repo, &["rev-parse", "HEAD"])
        .await
        .context("failed reading live repository HEAD after sandbox loop")?;
    let status_after = run_git_checked(&resolved_repo, &["status", "--porcelain"])
        .await
        .context("failed reading live repository status after sandbox loop")?;
    let live_repo_untouched = head_before == head_after && status_before == status_after;

    let report = S8SandboxLoopReport {
        run_id: run_id.clone(),
        verified: execution.verified,
        rounds_used: execution.rounds.len(),
        proposal_id: execution.proposal_id,
        live_repo_untouched,
        rounds: execution.rounds,
        negative_entries_recorded: execution.negative_entries_recorded,
    };

    persist_loop_report(&config.workspace_dir, &report)?;
    Ok(report)
}

struct LoopExecutionResult {
    verified: bool,
    proposal_id: Option<String>,
    rounds: Vec<S8RoundOutcome>,
    negative_entries_recorded: usize,
}

async fn execute_sandbox_rounds(
    config: &Config,
    request: &S8SandboxLoopRequest,
    resolved_repo: &Path,
    scratch_parent: &Path,
    worktree_dir: &Path,
    run_id: &str,
    max_rounds: usize,
) -> Result<LoopExecutionResult> {
    let mut rounds = Vec::with_capacity(max_rounds);
    let mut verified = false;
    let mut proposal_id = None;
    let mut negative_entries_recorded = 0usize;
    let mut last_error = String::new();
    let mut last_diff: Option<String> = None;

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

        // Reset isolated worktree cleanly before every round.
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
                diff_sha256,
            });
            last_error = error_summary;
            last_diff = Some(candidate_diff);
            continue;
        }

        // Execute verification command inside the isolated worktree.
        let verify_outcome = run_verify_command(worktree_dir, &request.verify_cmd).await;
        if verify_outcome.passed {
            let staged =
                stage_verified_proposal(config, request, resolved_repo, run_id, round, &candidate_diff).await?;
            proposal_id = Some(staged.proposal_id);
            verified = true;
            rounds.push(S8RoundOutcome {
                round,
                applied_cleanly: true,
                verify_exit_code: verify_outcome.exit_code,
                verify_passed: true,
                error_summary: String::new(),
                diff_sha256,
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

        rounds.push(S8RoundOutcome {
            round,
            applied_cleanly: true,
            verify_exit_code: verify_outcome.exit_code,
            verify_passed: false,
            error_summary: error_summary.clone(),
            diff_sha256,
        });
        last_error = error_summary;
        last_diff = Some(candidate_diff);
    }

    Ok(LoopExecutionResult {
        verified,
        proposal_id,
        rounds,
        negative_entries_recorded,
    })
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

    let lesson_block = render_lesson_context(&config.workspace_dir, &["rust", "code", "s8"], 6, 1600)
        .ok()
        .flatten();
    let negative_block = render_negative_constraints(
        &config.workspace_dir,
        NegativeDomain::S8CodeProposal,
        &[request.title.as_str()],
        5,
    )
    .ok()
    .flatten();

    let system = "You are OpenPRX's S8 sandbox code proposer. Output ONLY a valid unified diff (`--- a/<path>` / `+++ b/<path>` / `@@ ... @@`) that applies cleanly and passes the verification command. Never include prose outside the diff.";
    let mut prompt = format!(
        "Round: {round}\nTitle: {}\nGoal: {}\nVerification command: {}\nRepository tracked files:\n{}\n{}",
        request.title,
        request.goal,
        request.verify_cmd,
        tracked_files.join("\n"),
        file_context
    );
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
) -> Result<CodeProposalRecord> {
    let target_files = extract_diff_paths(verified_diff);
    let evidence = vec![
        format!("s8_sandbox_loop:{run_id}:round:{round}"),
        format!("verify_cmd:{}", request.verify_cmd),
    ];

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
            live_repo_untouched: true,
        },
    };

    let pr_draft = format!(
        "# S8 Verified Sandbox Proposal: {}\n\n- **Proposal ID**: `{}`\n- **Status**: `{}`\n- **Sandbox Run**: `{run_id}` (round {round})\n- **Verification Command**: `{}` (PASS)\n\n## Goal\n\n{}\n\n## Candidate Patch\n\n```diff\n{}\n```\n",
        record.title,
        record.proposal_id,
        record.status.as_str(),
        request.verify_cmd,
        record.hypothesis,
        verified_diff.trim_end(),
    );
    let record_bytes = serde_json::to_vec_pretty(&record)?;
    write_private_dir(&proposal_dir)?;
    write_private_file(&patch_path, verified_diff.as_bytes())?;
    write_private_file(&pr_draft_path, pr_draft.as_bytes())?;
    write_private_file(&record_path, &record_bytes)?;
    Ok(record)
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
        };

        let report = run_s8_sandbox_loop(&config, &request)
            .await
            .expect("test: sandbox loop completes");

        assert!(report.verified, "test: round 2 should pass verification");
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
