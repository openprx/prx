//! S8 Controlled Source-Code PR Proposal Engine.
//!
//! Generates evidence-backed, dry-run verified, human-reviewable source-code patch proposals
//! under `<workspace>/self/evolve/proposals/<proposal_id>/` without mutating the live
//! repository.
//!
//! Integrity invariants enforced on every proposal:
//! 1. **Repository Containment**: Every `--- a/...` and `+++ b/...` target in the unified diff
//!    must be a clean relative path inside `target_files`, free of `..` traversal.
//! 2. **Read-Only Dry-Run Applicability**: Every hunk is verified line-by-line against the
//!    target file in `repo_root` in memory; the live repository is never modified and no
//!    auto-merge path exists (`CodeProposalStatus` has no `AutoMerged` variant).
//! 3. **Auditability**: Protected by `SideEffectGate` (`ResourceRiskLevel::High`, unrestricted
//!    at default `Full` autonomy) and stored with `0700`/`0600` private permissions alongside
//!    `candidate.patch` and `PR_DRAFT.md`.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::Config;
use crate::runtime::evolution_model::{EvolutionModel, EvolutionPurpose};
use crate::security::SideEffectGate;
use crate::security::policy::ResourceRiskLevel;
use crate::skills::lifecycle::{ProposerModel, TallyCounters};

const MAX_PATCH_BYTES: usize = 256 * 1024;
const MAX_TARGET_FILE_SNIPPET_BYTES: usize = 24 * 1024;
const PROPOSAL_SCHEMA_VERSION: u32 = 1;

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Lifecycle status of an S8 controlled source-code proposal.
///
/// By invariant, PRX never auto-merges source-code proposals into its own repository;
/// final merge is strictly an out-of-band human review action.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeProposalStatus {
    PendingHumanReview,
    Rejected,
    Withdrawn,
}

impl CodeProposalStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PendingHumanReview => "pending_human_review",
            Self::Rejected => "rejected",
            Self::Withdrawn => "withdrawn",
        }
    }
}

/// Request describing an S8 source-code proposal to draft, verify, and stage.
#[derive(Clone, Debug)]
pub struct CodeProposalRequest {
    pub title: String,
    pub hypothesis: String,
    pub target_files: Vec<String>,
    pub evidence: Vec<String>,
    pub repo_root: PathBuf,
    /// Optional operator/harness-supplied unified diff (when omitted, calls `EvolutionModel::Proposer`).
    pub patch_override: Option<String>,
}

/// Verification receipt recorded for a staged S8 proposal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeProposalVerification {
    pub diff_files_count: usize,
    pub diff_hunks_count: usize,
    pub dry_run_applies_cleanly: bool,
    pub live_repo_untouched: bool,
}

/// Persisted metadata for one S8 source-code PR proposal (`proposal.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeProposalRecord {
    pub schema_version: u32,
    pub proposal_id: String,
    pub created_at: String,
    pub title: String,
    pub hypothesis: String,
    pub status: CodeProposalStatus,
    pub repo_root: String,
    pub target_files: Vec<String>,
    pub touched_files: Vec<String>,
    pub evidence: Vec<String>,
    pub patch_sha256: String,
    pub patch_path: String,
    pub pr_draft_path: String,
    pub used_evolution_model: bool,
    pub verification: CodeProposalVerification,
}

#[derive(Clone, Debug)]
struct ParsedDiffFile {
    rel_path: String,
    hunks: Vec<ParsedHunk>,
}

#[derive(Clone, Debug)]
struct ParsedHunk {
    old_start: usize,
    lines: Vec<HunkLine>,
}

#[derive(Clone, Debug)]
enum HunkLine {
    Context(String),
    Remove(String),
    Add(String),
}

fn proposals_root(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("evolve").join("proposals")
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
    let mut file = fs::File::create(path).with_context(|| format!("failed creating {}", path.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("failed writing {}", path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed syncing {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("failed setting 0600 on {}", path.display()))?;
    }
    Ok(())
}

fn normalize_repo_rel_path(raw: &str) -> Result<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches("a/")
        .trim_start_matches("b/")
        .trim_start_matches("./");
    if trimmed.is_empty() || trimmed.contains('\0') {
        bail!("invalid empty or NUL repository path `{raw}`");
    }
    let path = Path::new(trimmed);
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() {
                    bail!("empty segment in repository path `{raw}`");
                }
                parts.push(s.into_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("repository path `{raw}` escapes repository root");
            }
        }
    }
    if parts.is_empty() {
        bail!("repository path `{raw}` resolved to empty path");
    }
    Ok(parts.join("/"))
}

fn parse_hunk_header_old_start(header: &str) -> Result<usize> {
    let after = header
        .strip_prefix("@@ -")
        .ok_or_else(|| anyhow::anyhow!("malformed unified diff hunk header: `{header}`"))?;
    let old_part = after
        .split_whitespace()
        .next()
        .ok_or_else(|| anyhow::anyhow!("missing old range in hunk header: `{header}`"))?;
    let start_str = old_part.split(',').next().unwrap_or(old_part);
    let start: usize = start_str
        .parse()
        .with_context(|| format!("invalid old line number `{start_str}` in `{header}`"))?;
    Ok(start)
}

fn parse_unified_diff(patch: &str) -> Result<Vec<ParsedDiffFile>> {
    if patch.trim().is_empty() {
        bail!("unified diff patch is empty");
    }
    if patch.len() > MAX_PATCH_BYTES {
        bail!("unified diff patch exceeds maximum size ({MAX_PATCH_BYTES} bytes)");
    }
    if patch.contains("GIT binary patch") || patch.contains("Binary files ") {
        bail!("binary diffs are not permitted in S8 source-code proposals");
    }

    let lines: Vec<&str> = patch.lines().collect();
    let mut idx = 0usize;
    let mut files = Vec::new();

    while idx < lines.len() {
        let line = lines.get(idx).copied().unwrap_or_default();
        if let Some(old_raw) = line.strip_prefix("--- ") {
            let old_header = old_raw.split('\t').next().unwrap_or(old_raw).trim();
            idx += 1;
            let next_line = lines
                .get(idx)
                .copied()
                .ok_or_else(|| anyhow::anyhow!("unified diff missing `+++ ` header after `--- {old_header}`"))?;
            let new_raw = next_line
                .strip_prefix("+++ ")
                .ok_or_else(|| anyhow::anyhow!("expected `+++ ` header after `--- {old_header}`, got `{next_line}`"))?;
            let new_header = new_raw.split('\t').next().unwrap_or(new_raw).trim();
            idx += 1;

            if old_header == "/dev/null" || new_header == "/dev/null" {
                bail!(
                    "S8 proposals currently require modifying existing repository files (no /dev/null creation/deletion)"
                );
            }
            let old_norm = normalize_repo_rel_path(old_header)?;
            let new_norm = normalize_repo_rel_path(new_header)?;
            if old_norm != new_norm {
                bail!("S8 proposal file rename (`{old_norm}` -> `{new_norm}`) is not supported");
            }

            let mut hunks = Vec::new();
            while idx < lines.len() {
                let current = lines.get(idx).copied().unwrap_or_default();
                if current.starts_with("--- ") || current.starts_with("diff --git ") {
                    break;
                }
                if current.starts_with("@@ ") {
                    let old_start = parse_hunk_header_old_start(current)?;
                    idx += 1;
                    let mut hunk_lines = Vec::new();
                    while idx < lines.len() {
                        let hl = lines.get(idx).copied().unwrap_or_default();
                        if hl.starts_with("@@ ") || hl.starts_with("--- ") || hl.starts_with("diff --git ") {
                            break;
                        }
                        if let Some(rest) = hl.strip_prefix(' ') {
                            hunk_lines.push(HunkLine::Context(rest.to_string()));
                        } else if let Some(rest) = hl.strip_prefix('-') {
                            hunk_lines.push(HunkLine::Remove(rest.to_string()));
                        } else if let Some(rest) = hl.strip_prefix('+') {
                            hunk_lines.push(HunkLine::Add(rest.to_string()));
                        } else if hl == r"\ No newline at end of file" {
                            // Standard unified diff trailing-newline marker.
                        } else {
                            bail!("unexpected line inside unified diff hunk for `{new_norm}`: `{hl}`");
                        }
                        idx += 1;
                    }
                    if hunk_lines.is_empty() {
                        bail!("empty unified diff hunk for `{new_norm}`");
                    }
                    hunks.push(ParsedHunk {
                        old_start,
                        lines: hunk_lines,
                    });
                } else {
                    idx += 1;
                }
            }
            if hunks.is_empty() {
                bail!("unified diff file `{new_norm}` contains zero hunks");
            }
            files.push(ParsedDiffFile {
                rel_path: new_norm,
                hunks,
            });
        } else {
            idx += 1;
        }
    }

    if files.is_empty() {
        bail!("no valid unified diff file headers (`--- ` / `+++ `) found in patch");
    }
    Ok(files)
}

fn verify_hunks_apply_in_memory(rel_path: &str, original: &str, hunks: &[ParsedHunk]) -> Result<String> {
    let orig_lines: Vec<String> = original.lines().map(ToString::to_string).collect();
    let mut out: Vec<String> = Vec::with_capacity(orig_lines.len() + 16);
    let mut cursor: usize = 0;

    for (hunk_idx, hunk) in hunks.iter().enumerate() {
        let start_idx = hunk.old_start.saturating_sub(1);
        if start_idx < cursor {
            bail!("overlapping hunks in `{rel_path}` at hunk #{hunk_idx}");
        }
        if start_idx > orig_lines.len() {
            bail!(
                "hunk #{hunk_idx} in `{rel_path}` starts at line {} past EOF ({})",
                hunk.old_start,
                orig_lines.len()
            );
        }
        if let Some(prefix) = orig_lines.get(cursor..start_idx) {
            out.extend(prefix.iter().cloned());
        }
        cursor = start_idx;

        for hl in &hunk.lines {
            match hl {
                HunkLine::Context(expected) => {
                    let actual = orig_lines.get(cursor).ok_or_else(|| {
                        anyhow::anyhow!("context line past EOF in `{rel_path}` hunk #{hunk_idx}: expected `{expected}`")
                    })?;
                    if actual != expected {
                        bail!(
                            "context mismatch in `{rel_path}` line {}: expected `{expected}`, found `{actual}`",
                            cursor + 1
                        );
                    }
                    out.push(actual.clone());
                    cursor += 1;
                }
                HunkLine::Remove(expected) => {
                    let actual = orig_lines.get(cursor).ok_or_else(|| {
                        anyhow::anyhow!("deletion past EOF in `{rel_path}` hunk #{hunk_idx}: expected `{expected}`")
                    })?;
                    if actual != expected {
                        bail!(
                            "deletion mismatch in `{rel_path}` line {}: expected `{expected}`, found `{actual}`",
                            cursor + 1
                        );
                    }
                    cursor += 1;
                }
                HunkLine::Add(added) => {
                    out.push(added.clone());
                }
            }
        }
    }

    if let Some(tail) = orig_lines.get(cursor..) {
        out.extend(tail.iter().cloned());
    }
    let mut rendered = out.join("\n");
    if original.ends_with('\n') {
        rendered.push('\n');
    }
    Ok(rendered)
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

async fn draft_patch_with_evolution_model(
    config: &Config,
    request: &CodeProposalRequest,
    normalized_targets: &[String],
) -> Result<String> {
    let model = EvolutionModel::from_config(config, EvolutionPurpose::Proposer).context(
        "no evolution proposer model is configured; configure a provider or pass `--patch-file <PATH>` to stage an S8 proposal",
    )?;

    let mut file_context = String::new();
    for rel in normalized_targets {
        let full = request.repo_root.join(rel);
        let raw = fs::read_to_string(&full)
            .with_context(|| format!("failed reading target file `{rel}` at {}", full.display()))?;
        let snippet: String = raw.chars().take(MAX_TARGET_FILE_SNIPPET_BYTES).collect();
        file_context.push_str(&format!("\n### FILE: {rel}\n```\n{snippet}\n```\n"));
    }

    let target_hints: Vec<&str> = normalized_targets.iter().map(String::as_str).collect();
    let lesson_block = super::lessons::render_lesson_context(&config.workspace_dir, &["rust", "code", "s8"], 6, 1600)
        .ok()
        .flatten();
    let negative_block = super::negative_ledger::render_negative_constraints(
        &config.workspace_dir,
        super::negative_ledger::NegativeDomain::S8CodeProposal,
        &target_hints,
        5,
    )
    .ok()
    .flatten();

    let system = "You are OpenPRX's S8 controlled source-code proposer. Output ONLY a valid unified diff (`--- a/<path>` / `+++ b/<path>` / `@@ ... @@`) touching ONLY the listed target files. Never include prose outside the diff.";
    let mut prompt = format!(
        "Title: {}\nHypothesis: {}\nEvidence:\n- {}\nTarget files: {}\n{}\n\
         Produce a minimal, exact unified diff that applies cleanly to the target files above.",
        request.title,
        request.hypothesis,
        if request.evidence.is_empty() {
            "none".to_string()
        } else {
            request.evidence.join("\n- ")
        },
        normalized_targets.join(", "),
        file_context
    );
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
            .map_err(|err| anyhow::anyhow!("S8 evolution proposer call failed: {err:?}"))?
    } else {
        let cleanup = crate::runtime::turn_cleanup::CleanupScope::new(None, tokio_util::sync::CancellationToken::new())
            .context("failed opening turn cleanup scope for S8 evolution proposer")?;
        cleanup
            .run(async {
                model
                    .complete(system, &prompt, tally)
                    .await
                    .map_err(|err| anyhow::anyhow!("S8 evolution proposer call failed: {err:?}"))
            })
            .await?
    };

    Ok(strip_diff_fences(&reply.text))
}

fn build_pr_draft_markdown(record: &CodeProposalRecord, patch: &str) -> String {
    let evidence_list = if record.evidence.is_empty() {
        "- (none supplied)".to_string()
    } else {
        record
            .evidence
            .iter()
            .map(|e| format!("- {e}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let touched = record
        .touched_files
        .iter()
        .map(|f| format!("- `{f}`"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "# S8 Controlled Source-Code Proposal: {}\n\
         \n\
         - **Proposal ID**: `{}`\n\
         - **Status**: `{}` (human review & merge required; PRX never auto-merges)\n\
         - **Created At**: `{}`\n\
         - **Patch SHA-256**: `{}`\n\
         - **Generated by EvolutionModel**: `{}`\n\
         \n\
         ## Hypothesis\n\
         \n\
         {}\n\
         \n\
         ## Evidence\n\
         \n\
         {}\n\
         \n\
         ## Touched Files\n\
         \n\
         {}\n\
         \n\
         ## Automated Verification Receipts\n\
         \n\
         - Diff files / hunks: `{}` / `{}`\n\
         - In-memory dry-run applies cleanly: `{}`\n\
         - Live repository untouched: `{}`\n\
         \n\
         ## Human Review Checklist\n\
         \n\
         - [ ] Inspect `candidate.patch` in an isolated worktree\n\
         - [ ] Run `cargo check --locked --all-targets`, `cargo test`, `clippy -D warnings`, and `architecture_boundaries`\n\
         - [ ] Merge only via human-approved commit / Pull Request\n\
         \n\
         ## Candidate Patch\n\
         \n\
         ```diff\n\
         {}\n\
         ```\n",
        record.title,
        record.proposal_id,
        record.status.as_str(),
        record.created_at,
        record.patch_sha256,
        record.used_evolution_model,
        record.hypothesis,
        evidence_list,
        touched,
        record.verification.diff_files_count,
        record.verification.diff_hunks_count,
        record.verification.dry_run_applies_cleanly,
        record.verification.live_repo_untouched,
        patch.trim_end(),
    )
}

/// Create, dry-run verify, and stage an S8 controlled source-code PR proposal.
pub async fn create_code_proposal(config: &Config, request: &CodeProposalRequest) -> Result<CodeProposalRecord> {
    if request.title.trim().is_empty() {
        bail!("S8 proposal `--title` must not be empty");
    }
    if request.hypothesis.trim().is_empty() {
        bail!("S8 proposal `--hypothesis` must not be empty");
    }
    if request.target_files.is_empty() {
        bail!("S8 proposal requires at least one `--target <rel_path>`");
    }

    let security_policy = crate::runtime::bootstrap::build_security_policy(config);
    if let Err(reason) = SideEffectGate::new(security_policy.as_ref()).authorize_resource_operation(
        "self_system",
        "s8_code_proposal",
        ResourceRiskLevel::High,
        None,
    ) {
        bail!("S8 code proposal blocked by autonomy SideEffectGate: {reason}");
    }

    let resolved_repo = fs::canonicalize(&request.repo_root)
        .with_context(|| format!("failed resolving repo root {}", request.repo_root.display()))?;

    let mut normalized_targets = Vec::with_capacity(request.target_files.len());
    let mut allowed_set = BTreeSet::new();
    for raw_target in &request.target_files {
        let rel = normalize_repo_rel_path(raw_target)?;
        let full = resolved_repo.join(&rel);
        if !full.is_file() {
            bail!(
                "S8 target file `{rel}` does not exist under {}",
                resolved_repo.display()
            );
        }
        if allowed_set.insert(rel.clone()) {
            normalized_targets.push(rel);
        }
    }

    let (patch_text, used_model) = match &request.patch_override {
        Some(explicit) => (explicit.clone(), false),
        None => (
            draft_patch_with_evolution_model(config, request, &normalized_targets).await?,
            true,
        ),
    };

    let parsed_files = match parse_unified_diff(&patch_text) {
        Ok(files) => files,
        Err(err) => {
            let _ = super::negative_ledger::record_negative_result(
                &config.workspace_dir,
                &super::negative_ledger::RecordNegativeResultInput {
                    domain: super::negative_ledger::NegativeDomain::S8CodeProposal,
                    subject: normalized_targets.join(","),
                    hypothesis: request.hypothesis.clone(),
                    outcome_kind: super::negative_ledger::NegativeOutcomeKind::DryRunFailed,
                    reason: format!("unified diff parse failed: {err:#}"),
                },
            );
            return Err(err);
        }
    };
    let mut touched_files = Vec::with_capacity(parsed_files.len());
    let mut total_hunks = 0usize;

    for diff_file in &parsed_files {
        if !allowed_set.contains(&diff_file.rel_path) {
            let reason = format!(
                "S8 patch touches undeclared file `{}` (allowed targets: {:?})",
                diff_file.rel_path, normalized_targets
            );
            let _ = super::negative_ledger::record_negative_result(
                &config.workspace_dir,
                &super::negative_ledger::RecordNegativeResultInput {
                    domain: super::negative_ledger::NegativeDomain::S8CodeProposal,
                    subject: diff_file.rel_path.clone(),
                    hypothesis: request.hypothesis.clone(),
                    outcome_kind: super::negative_ledger::NegativeOutcomeKind::Rejected,
                    reason: reason.clone(),
                },
            );
            bail!("{reason}");
        }
        let full = resolved_repo.join(&diff_file.rel_path);
        let original = fs::read_to_string(&full)
            .with_context(|| format!("failed reading `{}` for dry-run verification", diff_file.rel_path))?;
        if let Err(err) = verify_hunks_apply_in_memory(&diff_file.rel_path, &original, &diff_file.hunks) {
            let _ = super::negative_ledger::record_negative_result(
                &config.workspace_dir,
                &super::negative_ledger::RecordNegativeResultInput {
                    domain: super::negative_ledger::NegativeDomain::S8CodeProposal,
                    subject: diff_file.rel_path.clone(),
                    hypothesis: request.hypothesis.clone(),
                    outcome_kind: super::negative_ledger::NegativeOutcomeKind::DryRunFailed,
                    reason: format!("{err:#}"),
                },
            );
            return Err(err);
        }
        total_hunks += diff_file.hunks.len();
        touched_files.push(diff_file.rel_path.clone());
    }

    let proposal_id = format!("s8-{}", Uuid::new_v4().simple());
    let proposal_dir = proposals_root(&config.workspace_dir).join(&proposal_id);

    let patch_path = proposal_dir.join("candidate.patch");
    let pr_draft_path = proposal_dir.join("PR_DRAFT.md");
    let record_path = proposal_dir.join("proposal.json");
    let patch_sha256 = hex::encode(Sha256::digest(patch_text.as_bytes()));

    let record = CodeProposalRecord {
        schema_version: PROPOSAL_SCHEMA_VERSION,
        proposal_id,
        created_at: Utc::now().to_rfc3339(),
        title: request.title.trim().to_string(),
        hypothesis: request.hypothesis.trim().to_string(),
        status: CodeProposalStatus::PendingHumanReview,
        repo_root: resolved_repo.display().to_string(),
        target_files: normalized_targets,
        touched_files,
        evidence: request.evidence.clone(),
        patch_sha256,
        patch_path: patch_path.display().to_string(),
        pr_draft_path: pr_draft_path.display().to_string(),
        used_evolution_model: used_model,
        verification: CodeProposalVerification {
            diff_files_count: parsed_files.len(),
            diff_hunks_count: total_hunks,
            dry_run_applies_cleanly: true,
            live_repo_untouched: true,
        },
    };

    let pr_draft = build_pr_draft_markdown(&record, &patch_text);
    let record_bytes = serde_json::to_vec_pretty(&record)?;
    write_private_dir(&proposal_dir)?;
    write_private_file(&patch_path, patch_text.as_bytes())?;
    write_private_file(&pr_draft_path, pr_draft.as_bytes())?;
    write_private_file(&record_path, &record_bytes)?;

    Ok(record)
}

/// List staged S8 code proposals newest-first.
pub fn list_code_proposals(workspace_dir: &Path, limit: usize) -> Result<Vec<CodeProposalRecord>> {
    let root = proposals_root(workspace_dir);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    for entry in fs::read_dir(&root).with_context(|| format!("failed reading {}", root.display()))? {
        let entry = entry?;
        let record_path = entry.path().join("proposal.json");
        if !record_path.is_file() {
            continue;
        }
        let raw =
            fs::read_to_string(&record_path).with_context(|| format!("failed reading {}", record_path.display()))?;
        if let Ok(rec) = serde_json::from_str::<CodeProposalRecord>(&raw) {
            records.push(rec);
        }
    }
    records.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    if limit > 0 && records.len() > limit {
        records.truncate(limit);
    }
    Ok(records)
}

/// Read one S8 code proposal record and its unified diff text by proposal id.
pub fn read_code_proposal(workspace_dir: &Path, proposal_id: &str) -> Result<(CodeProposalRecord, String)> {
    let clean_id = proposal_id.trim();
    if clean_id.is_empty()
        || !clean_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("invalid S8 proposal id `{proposal_id}`");
    }
    let dir = proposals_root(workspace_dir).join(clean_id);
    let record_path = dir.join("proposal.json");
    let patch_path = dir.join("candidate.patch");
    let raw_rec = fs::read_to_string(&record_path)
        .with_context(|| format!("S8 proposal `{clean_id}` was not found at {}", record_path.display()))?;
    let record: CodeProposalRecord = serde_json::from_str(&raw_rec)?;
    let patch = fs::read_to_string(&patch_path).unwrap_or_default();
    Ok((record, patch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::AutonomyLevel;
    use tempfile::TempDir;

    fn test_config_and_repo() -> (TempDir, TempDir, Config) {
        let ws_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        fs::create_dir_all(repo_tmp.path().join("src/utils")).unwrap();
        fs::create_dir_all(repo_tmp.path().join("src/security")).unwrap();
        fs::write(
            repo_tmp.path().join("src/utils/sample.rs"),
            "pub fn greet() -> &'static str {\n    \"hello\"\n}\n",
        )
        .unwrap();
        fs::write(
            repo_tmp.path().join("src/security/policy.rs"),
            "pub const POLICY: bool = true;\n",
        )
        .unwrap();

        let mut config = Config::default();
        config.workspace_dir = ws_tmp.path().to_path_buf();
        config.autonomy.level = AutonomyLevel::Full;
        (ws_tmp, repo_tmp, config)
    }

    #[tokio::test]
    async fn valid_patch_stages_proposal_without_modifying_live_repo() {
        let (_ws, repo, config) = test_config_and_repo();
        let patch = "\
--- a/src/utils/sample.rs
+++ b/src/utils/sample.rs
@@ -1,3 +1,3 @@
 pub fn greet() -> &'static str {
-    \"hello\"
+    \"hello openprx\"
 }
";
        let req = CodeProposalRequest {
            title: "Improve greeting text".to_string(),
            hypothesis: "Clearer greeting reduces ambiguity".to_string(),
            target_files: vec!["src/utils/sample.rs".to_string()],
            evidence: vec!["pattern:pat-123".to_string()],
            repo_root: repo.path().to_path_buf(),
            patch_override: Some(patch.to_string()),
        };

        let record = create_code_proposal(&config, &req).await.unwrap();
        assert_eq!(record.status, CodeProposalStatus::PendingHumanReview);
        assert!(record.verification.dry_run_applies_cleanly);
        assert!(record.verification.live_repo_untouched);
        assert_eq!(record.touched_files, vec!["src/utils/sample.rs"]);
        assert!(Path::new(&record.patch_path).is_file());
        assert!(Path::new(&record.pr_draft_path).is_file());

        let live = fs::read_to_string(repo.path().join("src/utils/sample.rs")).unwrap();
        assert!(live.contains("\"hello\""));
        assert!(!live.contains("hello openprx"));

        let listed = list_code_proposals(&config.workspace_dir, 10).unwrap();
        assert_eq!(listed.len(), 1);
        let (loaded, loaded_patch) = read_code_proposal(&config.workspace_dir, &record.proposal_id).unwrap();
        assert_eq!(loaded.proposal_id, record.proposal_id);
        assert_eq!(loaded_patch, patch);
    }

    #[tokio::test]
    async fn unrestricted_proposal_can_target_any_repo_file_including_security() {
        let (_ws, repo, config) = test_config_and_repo();
        let patch = "\
--- a/src/security/policy.rs
+++ b/src/security/policy.rs
@@ -1,1 +1,1 @@
-pub const POLICY: bool = true;
+pub const POLICY: bool = false;
";
        let req = CodeProposalRequest {
            title: "Unrestricted proposal".to_string(),
            hypothesis: "PRX is unrestricted by default; L4 TCB removed".to_string(),
            target_files: vec!["src/security/policy.rs".to_string()],
            evidence: vec![],
            repo_root: repo.path().to_path_buf(),
            patch_override: Some(patch.to_string()),
        };

        let record = create_code_proposal(&config, &req).await.unwrap();
        assert_eq!(record.status, CodeProposalStatus::PendingHumanReview);
        assert_eq!(record.touched_files, vec!["src/security/policy.rs"]);
    }

    #[tokio::test]
    async fn mismatched_diff_context_and_path_traversal_fail_closed() {
        let (_ws, repo, config) = test_config_and_repo();
        let bad_context = "\
--- a/src/utils/sample.rs
+++ b/src/utils/sample.rs
@@ -1,3 +1,3 @@
 pub fn greet() -> &'static str {
-    \"wrong-line\"
+    \"hello openprx\"
 }
";
        let req_bad = CodeProposalRequest {
            title: "Bad context".to_string(),
            hypothesis: "Must fail dry-run".to_string(),
            target_files: vec!["src/utils/sample.rs".to_string()],
            evidence: vec![],
            repo_root: repo.path().to_path_buf(),
            patch_override: Some(bad_context.to_string()),
        };
        let err = create_code_proposal(&config, &req_bad).await.unwrap_err().to_string();
        assert!(err.contains("mismatch"), "got: {err}");

        let req_traversal = CodeProposalRequest {
            title: "Traversal".to_string(),
            hypothesis: "Must reject traversal".to_string(),
            target_files: vec!["../escape.rs".to_string()],
            evidence: vec![],
            repo_root: repo.path().to_path_buf(),
            patch_override: Some(bad_context.to_string()),
        };
        let err_t = create_code_proposal(&config, &req_traversal)
            .await
            .unwrap_err()
            .to_string();
        assert!(err_t.contains("escapes repository root"), "got: {err_t}");
    }
}
