//! J2 Trajectory Exporter aligned 1:1 with Tensvode `prx-trajectory-v1` (`tv-train ingest`).
//!
//! Exports only approved, verified, secret-redacted `dev` (or explicitly enabled `train`)
//! multi-turn trajectories into an atomic frozen `dataset.jsonl` + `manifest.json` bundle:
//! - Strictly refuses/quarantines `blind`, `eval`, `holdout`, `test`, and `val` splits so
//!   blind evaluation answers never leak into training exports.
//! - Blocks any cross-split `group_id` overlap across both the input batch and caller-supplied
//!   forbidden evaluation group sets.
//! - Redacts all secrets across message contents, `tool_calls[].arguments`, metadata, and
//!   recovery summaries and verifies zero raw secret tokens survive before writing JSONL.
//! - Deduplicates deterministically by `(repo_id, task_family, group_id, time_bucket)` AND by
//!   `sample_id`.
//! - Enforces every `tv-train ingest` J2 structural invariant before emitting a line.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::security::redaction::{REDACTED, is_credential_key, redact_secrets};

use super::tv_contracts::{
    SCHEMA_SPLIT_REGISTRY_V1, TvSplitKind, TvSplitRegistryEntryV1, normalized_task_digest,
    validate_split_registry_entries, verify_no_duplicate_json_keys, verify_split_registry_coverage,
    write_canonical_jsonl_atomic,
};

/// Exact schema version required by Tensvode `tv-train ingest` (`prx-trajectory-v1`).
pub const PRX_TRAJECTORY_SCHEMA_V1: &str = "prx-trajectory-v1";

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Tool invocation emitted inside an `assistant` trajectory message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrxTrajectoryToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// Single chat/tool turn inside a `prx-trajectory-v1` sample.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrxTrajectoryMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<PrxTrajectoryToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

/// Canonical JSONL line format consumed 1:1 by Tensvode `tv-train ingest`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrxTrajectorySample {
    pub schema_version: String,
    pub sample_id: String,
    pub task_family: String,
    pub group_id: String,
    pub split: String,
    pub messages: Vec<PrxTrajectoryMessage>,
}

/// Frozen `manifest.json` paired with `dataset.jsonl` for 1:1 reconciliation and digest checks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrxTrajectoryManifest {
    pub schema_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub split: String,
    pub dataset_sha256: String,
    pub sample_count: usize,
    pub sample_ids: Vec<String>,
    pub group_ids: Vec<String>,
    pub exported_at: String,
}

/// Candidate trajectory submitted for J2 export screening, redaction, deduplication, and freezing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct J2TrajectoryCandidate {
    pub sample_id: String,
    #[serde(default)]
    pub repo_id: String,
    pub task_family: String,
    pub group_id: String,
    #[serde(default)]
    pub time_bucket: String,
    pub split: String,
    pub approved: bool,
    pub verified: bool,
    pub messages: Vec<PrxTrajectoryMessage>,
    #[serde(default)]
    pub recovery_summary: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default)]
    pub interrupted: bool,
    #[serde(default)]
    pub root_task: Option<String>,
    #[serde(default)]
    pub repo_commit: Option<String>,
    #[serde(default)]
    pub derived_from_patch: Option<String>,
}

/// Redacted diagnostic record routed out of `dataset.jsonl` into `diagnostics.jsonl` when a
/// trajectory is interrupted or fails R08 tool closure (`dangling_tool_call`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct J2DiagnosticSample {
    pub sample_id: String,
    pub group_id: String,
    pub split: String,
    pub interrupted: bool,
    pub diagnostic_reason: String,
    pub messages: Vec<PrxTrajectoryMessage>,
}

/// Configuration controlling J2 trajectory export split approval and leakage protection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct J2ExportOptions {
    /// Target split recorded in `manifest.json` (`"dev"` by default; `"train"` also permitted).
    pub target_split: String,
    /// When `true`, explicitly approved `"train"` samples are also accepted alongside `"dev"`.
    pub allow_train_split: bool,
    /// Known `group_id`s from `eval` / `blind` / `holdout` / `test` / `val` / `validation` /
    /// `sealed_test` splits that must never be exported to `dev`/`train`.
    pub forbidden_eval_group_ids: BTreeSet<String>,
    /// When `true`, enforces Tensvode v2.1 strict split taxonomy (`train` only; `"dev"` refused;
    /// `"validation"` and `"sealed_test"` treated as restricted eval splits).
    pub strict_v2_1_splits: bool,
    /// When `true`, routes redacted interrupted or `dangling_tool_call` trajectories to
    /// `diagnostics.jsonl` instead of discarding them into `rejected_invalid`.
    pub emit_diagnostics_pool: bool,
    /// When `true`, validates and writes `split_registry.jsonl` (`tv-split-registry-v1`) for
    /// exported `"train"` samples.
    pub emit_split_registry: bool,
    /// Known evaluation `root_task` strings that must never leak into training exports.
    pub forbidden_eval_root_tasks: BTreeSet<String>,
    /// Known evaluation `normalized_task_digest` values (64-char hex) that must never leak into
    /// training exports.
    pub forbidden_eval_normalized_digests: BTreeSet<String>,
    /// Optional run identifier isolating exported artifacts under `<output_dir>/<run_id>/` (B06).
    pub run_id: Option<String>,
    /// Optional full-coverage split registry; when set, every exported sample must match a
    /// registered `train` entry and unregistered roots/groups are rejected (B07).
    pub required_split_registry: Option<Vec<TvSplitRegistryEntryV1>>,
    /// Sealed leakage sentinels; any candidate containing a sentinel is quarantined before write (B10).
    pub sealed_leak_sentinels: BTreeSet<String>,
    /// When `true`, keeps multiple sibling rollouts sharing `(repo_id, task_family, group_id, time_bucket)`
    /// as long as their `sample_id` is distinct (B04 / R02).
    pub allow_same_group_rollouts: bool,
}

impl Default for J2ExportOptions {
    fn default() -> Self {
        Self {
            target_split: "dev".to_owned(),
            allow_train_split: false,
            forbidden_eval_group_ids: BTreeSet::new(),
            strict_v2_1_splits: false,
            emit_diagnostics_pool: false,
            emit_split_registry: false,
            forbidden_eval_root_tasks: BTreeSet::new(),
            forbidden_eval_normalized_digests: BTreeSet::new(),
            run_id: None,
            required_split_registry: None,
            sealed_leak_sentinels: BTreeSet::new(),
            allow_same_group_rollouts: false,
        }
    }
}

/// Diagnostic record for any candidate skipped, deduplicated, quarantined, or rejected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct J2ExportIssue {
    pub sample_id: Option<String>,
    pub group_id: Option<String>,
    pub reason: String,
}

/// Structured reconciliation report returned by [`export_j2_trajectories`].
///
/// Satisfies `total_candidates == exported + deduplicated + rejected_blind_or_leak + rejected_invalid + routed_to_diagnostics`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct J2ExportReport {
    pub schema_version: String,
    pub split: String,
    pub total_candidates: usize,
    pub exported: usize,
    pub deduplicated: usize,
    pub rejected_blind_or_leak: usize,
    pub rejected_invalid: usize,
    pub routed_to_diagnostics: usize,
    pub redacted_count: usize,
    pub exported_sample_ids: Vec<String>,
    pub exported_group_ids: Vec<String>,
    pub blocked_overlap_group_ids: Vec<String>,
    pub issues: Vec<J2ExportIssue>,
    pub dataset_sha256: String,
    pub jsonl_path: PathBuf,
    pub manifest_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_registry_path: Option<PathBuf>,
}

/// Export approved, verified, secret-redacted `prx-trajectory-v1` dev samples into an atomic
/// `dataset.jsonl` + `manifest.json` bundle under `output_dir`.
pub fn export_j2_trajectories(
    output_dir: &Path,
    candidates: &[J2TrajectoryCandidate],
    options: &J2ExportOptions,
) -> Result<J2ExportReport> {
    let target_split = options.target_split.trim().to_ascii_lowercase();
    if options.strict_v2_1_splits {
        if target_split != "train" {
            bail!(
                "refusing strict v2.1 J2 export for disallowed target split `{}` (only `train` permitted)",
                options.target_split
            );
        }
    } else if !is_training_split(&target_split) {
        bail!(
            "refusing J2 export for disallowed target split `{}` (only `dev` or `train` permitted)",
            options.target_split
        );
    }

    let effective_output_dir = if let Some(ref raw_run_id) = options.run_id {
        let trimmed = raw_run_id.trim();
        if trimmed.is_empty()
            || trimmed == "."
            || trimmed == ".."
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains('\0')
        {
            bail!("invalid J2 export run_id `{raw_run_id}`");
        }
        output_dir.join(trimmed)
    } else {
        output_dir.to_path_buf()
    };

    if let Some(ref registry) = options.required_split_registry {
        validate_split_registry_entries(registry)
            .context("required_split_registry failed tv-split-registry-v1 validation")?;
    }

    // Pass 1: collect every `group_id`, `root_task`, and `normalized_task_digest` that ever
    // appears in a restricted eval/blind/holdout/validation/sealed_test split so cross-split
    // leakage is impossible regardless of candidate order.
    let mut forbidden_eval_groups: BTreeSet<String> = options
        .forbidden_eval_group_ids
        .iter()
        .map(|g| g.trim().to_owned())
        .filter(|g| !g.is_empty())
        .collect();
    let mut forbidden_eval_groups_lower: BTreeSet<String> =
        forbidden_eval_groups.iter().map(|g| g.to_ascii_lowercase()).collect();
    let mut forbidden_eval_root_tasks: BTreeSet<String> = options
        .forbidden_eval_root_tasks
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let mut forbidden_eval_normalized_digests: BTreeSet<String> = options
        .forbidden_eval_normalized_digests
        .iter()
        .map(|d| d.trim().to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .collect();
    for root_task in &options.forbidden_eval_root_tasks {
        let trimmed = root_task.trim();
        if !trimmed.is_empty() {
            forbidden_eval_normalized_digests.insert(normalized_task_digest(trimmed));
        }
    }

    for candidate in candidates {
        let split = candidate.split.trim().to_ascii_lowercase();
        let group = candidate.group_id.trim();
        if is_restricted_eval_split(&split) {
            if !group.is_empty() {
                forbidden_eval_groups.insert(group.to_owned());
                forbidden_eval_groups_lower.insert(group.to_ascii_lowercase());
            }
            if let Some(root_task) = candidate.root_task.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                forbidden_eval_root_tasks.insert(root_task.to_ascii_lowercase());
                forbidden_eval_normalized_digests.insert(normalized_task_digest(root_task));
            }
        }
    }

    if let Some(ref registry) = options.required_split_registry {
        for entry in registry {
            if entry.split != TvSplitKind::Train {
                let g = entry.split_group_id.trim();
                if !g.is_empty() {
                    forbidden_eval_groups.insert(g.to_owned());
                    forbidden_eval_groups_lower.insert(g.to_ascii_lowercase());
                }
                let rt = entry.root_task.trim();
                if !rt.is_empty() {
                    forbidden_eval_root_tasks.insert(rt.to_ascii_lowercase());
                }
                forbidden_eval_normalized_digests.insert(entry.normalized_digest.clone());
            }
        }
    }

    let mut exported_samples: Vec<PrxTrajectorySample> = Vec::new();
    let mut diagnostic_samples: Vec<J2DiagnosticSample> = Vec::new();
    let mut split_registry_entries: Vec<TvSplitRegistryEntryV1> = Vec::new();
    let mut exported_sample_ids: Vec<String> = Vec::new();
    let mut exported_group_ids: Vec<String> = Vec::new();
    let mut exported_group_seen: BTreeSet<String> = BTreeSet::new();
    let mut blocked_overlap_groups: BTreeSet<String> = BTreeSet::new();
    let mut seen_sample_ids: BTreeSet<String> = BTreeSet::new();
    let mut seen_bucket_keys: BTreeSet<(String, String, String, String)> = BTreeSet::new();
    let mut issues: Vec<J2ExportIssue> = Vec::new();

    let mut deduplicated = 0usize;
    let mut rejected_blind_or_leak = 0usize;
    let mut rejected_invalid = 0usize;
    let mut routed_to_diagnostics = 0usize;
    let mut redacted_count = 0usize;

    // Pass 2: screen, redact, validate, and deduplicate each candidate.
    for candidate in candidates {
        let raw_sample_id = candidate.sample_id.trim();
        let raw_group_id = candidate.group_id.trim();
        let raw_task_family = candidate.task_family.trim();
        let raw_repo_id = candidate.repo_id.trim();
        let raw_time_bucket = candidate.time_bucket.trim();
        let raw_root_task = candidate.root_task.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let split = candidate.split.trim().to_ascii_lowercase();

        let issue_sid = (!raw_sample_id.is_empty()).then(|| raw_sample_id.to_owned());
        let issue_gid = (!raw_group_id.is_empty()).then(|| raw_group_id.to_owned());

        // 1. Strict blind/eval/holdout/validation/sealed_test quarantine (B05: before writing).
        if is_restricted_eval_split(&split) {
            rejected_blind_or_leak = rejected_blind_or_leak.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: issue_sid,
                group_id: issue_gid,
                reason: "disallowed_blind_or_eval_split".to_owned(),
            });
            continue;
        }

        if options.strict_v2_1_splits {
            if split == "dev" {
                rejected_blind_or_leak = rejected_blind_or_leak.saturating_add(1);
                issues.push(J2ExportIssue {
                    sample_id: issue_sid,
                    group_id: issue_gid,
                    reason: "ambiguous_dev_split_disallowed".to_owned(),
                });
                continue;
            }
            if split != "train" {
                rejected_invalid = rejected_invalid.saturating_add(1);
                issues.push(J2ExportIssue {
                    sample_id: issue_sid,
                    group_id: issue_gid,
                    reason: "unknown_split".to_owned(),
                });
                continue;
            }
        } else if split != "dev" && !(options.allow_train_split && split == "train") {
            if split == "train" {
                rejected_blind_or_leak = rejected_blind_or_leak.saturating_add(1);
                issues.push(J2ExportIssue {
                    sample_id: issue_sid,
                    group_id: issue_gid,
                    reason: "train_split_not_enabled".to_owned(),
                });
            } else {
                rejected_invalid = rejected_invalid.saturating_add(1);
                issues.push(J2ExportIssue {
                    sample_id: issue_sid,
                    group_id: issue_gid,
                    reason: "unknown_split".to_owned(),
                });
            }
            continue;
        }

        // 2. Cross-split `group_id`, `root_task`, and `normalized_task_digest` leakage barrier.
        let group_leaked = !raw_group_id.is_empty()
            && (forbidden_eval_groups.contains(raw_group_id)
                || (options.strict_v2_1_splits
                    && forbidden_eval_groups_lower.contains(&raw_group_id.to_ascii_lowercase())));
        if group_leaked {
            rejected_blind_or_leak = rejected_blind_or_leak.saturating_add(1);
            blocked_overlap_groups.insert(raw_group_id.to_owned());
            issues.push(J2ExportIssue {
                sample_id: issue_sid,
                group_id: issue_gid,
                reason: "cross_split_group_leakage".to_owned(),
            });
            continue;
        }

        if let Some(root_task) = raw_root_task {
            let task_lower = root_task.to_ascii_lowercase();
            let task_digest = normalized_task_digest(root_task);
            if forbidden_eval_root_tasks.contains(&task_lower)
                || forbidden_eval_normalized_digests.contains(&task_digest)
            {
                rejected_blind_or_leak = rejected_blind_or_leak.saturating_add(1);
                if !raw_group_id.is_empty() {
                    blocked_overlap_groups.insert(raw_group_id.to_owned());
                }
                issues.push(J2ExportIssue {
                    sample_id: issue_sid,
                    group_id: issue_gid,
                    reason: "cross_split_task_leakage".to_owned(),
                });
                continue;
            }
        }

        // 2b. Full-coverage split registry verification (B07).
        if let Some(ref registry) = options.required_split_registry {
            let root_for_registry = raw_root_task.unwrap_or(raw_sample_id);
            if verify_split_registry_coverage(registry, root_for_registry, raw_group_id, TvSplitKind::Train).is_err() {
                rejected_blind_or_leak = rejected_blind_or_leak.saturating_add(1);
                issues.push(J2ExportIssue {
                    sample_id: issue_sid,
                    group_id: issue_gid,
                    reason: "unregistered_or_mismatched_split_registry".to_owned(),
                });
                continue;
            }
        }

        // 3. Required metadata check.
        if raw_sample_id.is_empty() || raw_task_family.is_empty() || raw_group_id.is_empty() {
            rejected_invalid = rejected_invalid.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: issue_sid,
                group_id: issue_gid,
                reason: "missing_required_metadata".to_owned(),
            });
            continue;
        }

        // 4. Redact all secrets across messages, tool_calls[].arguments, metadata, and recovery summaries.
        let mut had_redaction = false;
        let sample_id = redact_and_track(raw_sample_id, &mut had_redaction);
        let task_family = redact_and_track(raw_task_family, &mut had_redaction);
        let group_id = redact_and_track(raw_group_id, &mut had_redaction);
        let repo_id = redact_and_track(raw_repo_id, &mut had_redaction);
        let time_bucket = redact_and_track(raw_time_bucket, &mut had_redaction);
        let redacted_root_task = raw_root_task.map(|rt| redact_and_track(rt, &mut had_redaction));
        let redacted_derived_patch = candidate
            .derived_from_patch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|p| redact_and_track(p, &mut had_redaction));

        if let Some(ref summary) = candidate.recovery_summary {
            let _ = redact_and_track(summary, &mut had_redaction);
        }
        for (k, v) in &candidate.metadata {
            if is_credential_key(k) {
                if !v.is_empty() {
                    had_redaction = true;
                }
            } else {
                let _ = redact_and_track(v, &mut had_redaction);
            }
        }

        let redacted_messages = redact_messages(&candidate.messages, &mut had_redaction);

        // 5. Interrupted trajectories MUST NEVER enter `dataset.jsonl`. Route redacted samples to
        // `diagnostics.jsonl` when enabled, otherwise count as `rejected_invalid`.
        if candidate.interrupted {
            let mut diag_sink = DiagnosticSink {
                emit_pool: options.emit_diagnostics_pool,
                samples: &mut diagnostic_samples,
                routed: &mut routed_to_diagnostics,
                rejected_invalid: &mut rejected_invalid,
                issues: &mut issues,
            };
            diag_sink.record(J2DiagnosticSample {
                sample_id,
                group_id,
                split,
                interrupted: true,
                diagnostic_reason: "interrupted_trajectory".to_owned(),
                messages: redacted_messages,
            })?;
            continue;
        }

        // 6. Approval & verification gate.
        if !candidate.approved || !candidate.verified {
            rejected_invalid = rejected_invalid.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: Some(sample_id),
                group_id: Some(group_id),
                reason: if !candidate.approved {
                    "unapproved_trajectory".to_owned()
                } else {
                    "unverified_trajectory".to_owned()
                },
            });
            continue;
        }

        // 7. Validate every `tv-train ingest` R08 / J2 structural invariant before dedup or writing.
        if let Err(reason) = validate_j2_messages(&redacted_messages) {
            if reason == "dangling_tool_call" {
                let mut diag_sink = DiagnosticSink {
                    emit_pool: options.emit_diagnostics_pool,
                    samples: &mut diagnostic_samples,
                    routed: &mut routed_to_diagnostics,
                    rejected_invalid: &mut rejected_invalid,
                    issues: &mut issues,
                };
                diag_sink.record(J2DiagnosticSample {
                    sample_id,
                    group_id,
                    split,
                    interrupted: false,
                    diagnostic_reason: "dangling_tool_call".to_owned(),
                    messages: redacted_messages,
                })?;
            } else {
                rejected_invalid = rejected_invalid.saturating_add(1);
                issues.push(J2ExportIssue {
                    sample_id: Some(sample_id),
                    group_id: Some(group_id),
                    reason: reason.to_owned(),
                });
            }
            continue;
        }

        // 8. Deterministic deduplication by `sample_id` AND by `(repo_id, task_family, group_id, time_bucket)`.
        let bucket_key = (
            repo_id.to_ascii_lowercase(),
            task_family.to_ascii_lowercase(),
            group_id.to_ascii_lowercase(),
            time_bucket.to_ascii_lowercase(),
        );
        if seen_sample_ids.contains(&sample_id) {
            deduplicated = deduplicated.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: Some(sample_id),
                group_id: Some(group_id),
                reason: "duplicate_sample_id".to_owned(),
            });
            continue;
        }
        if !options.allow_same_group_rollouts && seen_bucket_keys.contains(&bucket_key) {
            deduplicated = deduplicated.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: Some(sample_id),
                group_id: Some(group_id),
                reason: "duplicate_task_bucket".to_owned(),
            });
            continue;
        }

        let sample = PrxTrajectorySample {
            schema_version: PRX_TRAJECTORY_SCHEMA_V1.to_owned(),
            sample_id: sample_id.clone(),
            task_family,
            group_id: group_id.clone(),
            split: split.clone(),
            messages: redacted_messages,
        };

        // 9. Final zero-secret-leak & zero-sealed-sentinel verification on serialized JSONL line.
        let serialized_check = serde_json::to_string(&sample).context("failed serializing J2 trajectory sample")?;
        if options
            .sealed_leak_sentinels
            .iter()
            .any(|marker| !marker.is_empty() && serialized_check.contains(marker.as_str()))
        {
            rejected_blind_or_leak = rejected_blind_or_leak.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: Some(sample_id),
                group_id: Some(group_id),
                reason: "sealed_leakage_sentinel_detected".to_owned(),
            });
            continue;
        }
        if redact_secrets(&serialized_check) != serialized_check {
            rejected_invalid = rejected_invalid.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: Some(sample_id),
                group_id: Some(group_id),
                reason: "post_redaction_secret_detected".to_owned(),
            });
            continue;
        }

        if options.emit_split_registry && split == "train" {
            let registry_root_task = redacted_root_task.unwrap_or_else(|| sample_id.clone());
            let registry_digest = normalized_task_digest(&registry_root_task);
            let repo_commit = candidate
                .repo_commit
                .as_deref()
                .map(str::trim)
                .unwrap_or_default()
                .to_owned();
            split_registry_entries.push(TvSplitRegistryEntryV1 {
                schema_version: SCHEMA_SPLIT_REGISTRY_V1.to_owned(),
                split_group_id: group_id.clone(),
                source_id: sample_id.clone(),
                repo_commit,
                root_task: registry_root_task,
                normalized_digest: registry_digest,
                split: TvSplitKind::Train,
                derived_from_patch: redacted_derived_patch,
            });
        }

        seen_sample_ids.insert(sample_id.clone());
        seen_bucket_keys.insert(bucket_key);
        exported_sample_ids.push(sample_id);
        if exported_group_seen.insert(group_id.clone()) {
            exported_group_ids.push(group_id);
        }
        if had_redaction {
            redacted_count = redacted_count.saturating_add(1);
        }
        exported_samples.push(sample);
    }

    if options.emit_split_registry {
        validate_split_registry_entries(&split_registry_entries)
            .context("split_registry.jsonl failed tv-split-registry-v1 validation")?;
    }

    // Build exact JSONL bytes and compute SHA-256 over the exact persisted file bytes.
    let mut jsonl_bytes = Vec::new();
    for sample in &exported_samples {
        let line = serde_json::to_string(sample).context("failed serializing J2 trajectory sample")?;
        jsonl_bytes.extend_from_slice(line.as_bytes());
        jsonl_bytes.push(b'\n');
    }
    let dataset_sha256 = sha256_hex_lower(&jsonl_bytes);

    ensure_private_dir(&effective_output_dir)?;
    let jsonl_path = effective_output_dir.join("dataset.jsonl");
    let manifest_path = effective_output_dir.join("manifest.json");

    write_private_atomic_exact(&jsonl_path, &jsonl_bytes)?;

    let diagnostics_path = if options.emit_diagnostics_pool {
        let diag_path = effective_output_dir.join("diagnostics.jsonl");
        let _ = write_canonical_jsonl_atomic(&diag_path, &diagnostic_samples)?;
        Some(diag_path)
    } else {
        None
    };

    let split_registry_path = if options.emit_split_registry {
        let reg_path = effective_output_dir.join("split_registry.jsonl");
        let _ = write_canonical_jsonl_atomic(&reg_path, &split_registry_entries)?;
        Some(reg_path)
    } else {
        None
    };

    let manifest = PrxTrajectoryManifest {
        schema_version: PRX_TRAJECTORY_SCHEMA_V1.to_owned(),
        run_id: options.run_id.as_deref().map(|s| s.trim().to_owned()),
        split: target_split.clone(),
        dataset_sha256: dataset_sha256.clone(),
        sample_count: exported_sample_ids.len(),
        sample_ids: exported_sample_ids.clone(),
        group_ids: exported_group_ids.clone(),
        exported_at: Utc::now().to_rfc3339(),
    };
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest).context("failed serializing J2 manifest")?;
    manifest_bytes.push(b'\n');
    write_private_atomic_exact(&manifest_path, &manifest_bytes)?;

    Ok(J2ExportReport {
        schema_version: PRX_TRAJECTORY_SCHEMA_V1.to_owned(),
        split: target_split,
        total_candidates: candidates.len(),
        exported: exported_samples.len(),
        deduplicated,
        rejected_blind_or_leak,
        rejected_invalid,
        routed_to_diagnostics,
        redacted_count,
        exported_sample_ids,
        exported_group_ids,
        blocked_overlap_group_ids: blocked_overlap_groups.into_iter().collect(),
        issues,
        dataset_sha256,
        jsonl_path,
        manifest_path,
        diagnostics_path,
        split_registry_path,
    })
}

/// Verify an exported `dataset.jsonl` + `manifest.json` bundle end-to-end against every
/// Tensvode `prx-trajectory-v1` J2 invariant, exact SHA-256 digest, 1:1 `sample_id` parity,
/// split safety, and zero surviving raw secrets.
pub fn verify_j2_export_bundle(jsonl_path: &Path, manifest_path: &Path) -> Result<PrxTrajectoryManifest> {
    let raw_bytes =
        fs::read(jsonl_path).with_context(|| format!("failed reading J2 dataset {}", jsonl_path.display()))?;
    let actual_sha256 = sha256_hex_lower(&raw_bytes);

    let manifest_raw = fs::read_to_string(manifest_path)
        .with_context(|| format!("failed reading J2 manifest {}", manifest_path.display()))?;
    let manifest: PrxTrajectoryManifest = serde_json::from_str(&manifest_raw)
        .with_context(|| format!("failed parsing J2 manifest {}", manifest_path.display()))?;

    if manifest.schema_version != PRX_TRAJECTORY_SCHEMA_V1 {
        bail!("J2 manifest has invalid schema_version `{}`", manifest.schema_version);
    }
    if !is_training_split(&manifest.split) {
        bail!(
            "J2 manifest split `{}` is not an approved dev/train split",
            manifest.split
        );
    }
    if manifest.dataset_sha256 != actual_sha256 {
        bail!(
            "J2 manifest dataset_sha256 mismatch: expected {}, got {}",
            manifest.dataset_sha256,
            actual_sha256
        );
    }

    let raw_text = String::from_utf8(raw_bytes).context("J2 dataset.jsonl is not valid UTF-8")?;
    let mut parsed_ids = Vec::new();
    let mut seen_ids = BTreeSet::new();

    for (idx, raw_line) in raw_text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if redact_secrets(trimmed) != trimmed {
            bail!("unredacted secret detected on J2 dataset line {}", idx + 1);
        }
        verify_no_duplicate_json_keys(trimmed)
            .with_context(|| format!("duplicate JSON key on J2 dataset line {}", idx + 1))?;
        let sample: PrxTrajectorySample = serde_json::from_str(trimmed)
            .with_context(|| format!("malformed J2 trajectory JSON on line {}", idx + 1))?;
        if sample.schema_version != PRX_TRAJECTORY_SCHEMA_V1 {
            bail!("invalid schema_version `{}` on line {}", sample.schema_version, idx + 1);
        }
        if !is_training_split(&sample.split) {
            bail!("disallowed split `{}` on line {}", sample.split, idx + 1);
        }
        if !seen_ids.insert(sample.sample_id.clone()) {
            bail!("duplicate sample_id `{}` on line {}", sample.sample_id, idx + 1);
        }
        if let Err(reason) = validate_j2_messages(&sample.messages) {
            bail!("invalid J2 messages on line {}: {reason}", idx + 1);
        }
        parsed_ids.push(sample.sample_id);
    }

    if parsed_ids.len() != manifest.sample_count {
        bail!(
            "J2 manifest sample_count mismatch: manifest={} jsonl={}",
            manifest.sample_count,
            parsed_ids.len()
        );
    }
    if parsed_ids != manifest.sample_ids {
        bail!("J2 manifest sample_ids do not match dataset.jsonl 1:1");
    }

    Ok(manifest)
}

/// Validate a trajectory's `messages` against every `tv-train ingest` J2 + R08 1-to-1 tool
/// closure state-machine invariant.
pub fn validate_j2_messages(messages: &[PrxTrajectoryMessage]) -> std::result::Result<(), &'static str> {
    if messages.is_empty() {
        return Err("missing_messages");
    }

    let mut emitted_call_ids = BTreeSet::new();
    let mut consumed_call_ids = BTreeSet::new();
    let mut pending_call_ids = BTreeSet::new();
    let mut has_user = false;
    let mut has_assistant_target = false;

    for (idx, msg) in messages.iter().enumerate() {
        match msg.role.as_str() {
            "system" => {
                if !pending_call_ids.is_empty() {
                    return Err("dangling_tool_call");
                }
                if idx != 0 {
                    return Err("misplaced_system_role");
                }
                if !msg.tool_calls.is_empty() {
                    return Err("non_assistant_tool_calls");
                }
                if msg.tool_call_id.is_some() {
                    return Err("unexpected_tool_call_id");
                }
            }
            "user" => {
                if !pending_call_ids.is_empty() {
                    return Err("dangling_tool_call");
                }
                if !msg.tool_calls.is_empty() {
                    return Err("non_assistant_tool_calls");
                }
                if msg.tool_call_id.is_some() {
                    return Err("unexpected_tool_call_id");
                }
                has_user = true;
            }
            "assistant" => {
                if !pending_call_ids.is_empty() {
                    return Err("dangling_tool_call");
                }
                if msg.tool_call_id.is_some() {
                    return Err("unexpected_tool_call_id");
                }
                for tc in &msg.tool_calls {
                    let id = tc.id.trim();
                    let name = tc.name.trim();
                    if id.is_empty() {
                        return Err("missing_tool_call_id");
                    }
                    if name.is_empty() {
                        return Err("missing_tool_call_name");
                    }
                    if !emitted_call_ids.insert(id.to_owned()) {
                        return Err("duplicate_tool_call_id");
                    }
                    pending_call_ids.insert(id.to_owned());
                }
                if !msg.content.trim().is_empty() || !msg.tool_calls.is_empty() {
                    has_assistant_target = true;
                }
            }
            "tool" => {
                if !msg.tool_calls.is_empty() {
                    return Err("non_assistant_tool_calls");
                }
                let Some(tcid) = msg.tool_call_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err("orphan_tool_result");
                };
                if !emitted_call_ids.contains(tcid) {
                    return Err("orphan_tool_result");
                }
                if !consumed_call_ids.insert(tcid.to_owned()) {
                    return Err("duplicate_tool_result");
                }
                pending_call_ids.remove(tcid);
            }
            _ => return Err("invalid_role"),
        }
    }

    if !pending_call_ids.is_empty() {
        return Err("dangling_tool_call");
    }
    if !has_user {
        return Err("missing_user_message");
    }
    if !has_assistant_target {
        return Err("no_assistant_supervision");
    }
    Ok(())
}

struct DiagnosticSink<'a> {
    emit_pool: bool,
    samples: &'a mut Vec<J2DiagnosticSample>,
    routed: &'a mut usize,
    rejected_invalid: &'a mut usize,
    issues: &'a mut Vec<J2ExportIssue>,
}

impl DiagnosticSink<'_> {
    fn record(&mut self, diag: J2DiagnosticSample) -> Result<()> {
        let sample_id = diag.sample_id.clone();
        let group_id = diag.group_id.clone();
        let reason = diag.diagnostic_reason.clone();
        if self.emit_pool {
            let serialized_check = serde_json::to_string(&diag).context("failed serializing J2 diagnostic sample")?;
            if redact_secrets(&serialized_check) != serialized_check {
                *self.rejected_invalid = self.rejected_invalid.saturating_add(1);
                self.issues.push(J2ExportIssue {
                    sample_id: Some(sample_id),
                    group_id: Some(group_id),
                    reason: "post_redaction_secret_detected".to_owned(),
                });
                return Ok(());
            }
            self.samples.push(diag);
            *self.routed = self.routed.saturating_add(1);
        } else {
            *self.rejected_invalid = self.rejected_invalid.saturating_add(1);
        }
        self.issues.push(J2ExportIssue {
            sample_id: Some(sample_id),
            group_id: Some(group_id),
            reason,
        });
        Ok(())
    }
}

fn is_training_split(split: &str) -> bool {
    matches!(split, "dev" | "train")
}

fn is_restricted_eval_split(split: &str) -> bool {
    matches!(
        split,
        "blind" | "eval" | "holdout" | "test" | "val" | "validation" | "sealed_test"
    )
}

fn redact_and_track(raw: &str, redacted_any: &mut bool) -> String {
    let cleaned = redact_secrets(raw);
    if cleaned != raw {
        *redacted_any = true;
    }
    cleaned
}

fn redact_messages(messages: &[PrxTrajectoryMessage], redacted_any: &mut bool) -> Vec<PrxTrajectoryMessage> {
    messages
        .iter()
        .map(|msg| {
            let role = msg.role.trim().to_ascii_lowercase();
            let content = redact_and_track(&msg.content, redacted_any);
            let tool_calls = msg
                .tool_calls
                .iter()
                .map(|tc| PrxTrajectoryToolCall {
                    id: redact_and_track(tc.id.trim(), redacted_any),
                    name: redact_and_track(tc.name.trim(), redacted_any),
                    arguments: redact_tool_arguments_json(&tc.arguments, redacted_any),
                })
                .collect();
            let tool_call_id = msg
                .tool_call_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|id| redact_and_track(id, redacted_any));
            PrxTrajectoryMessage {
                role,
                content,
                tool_calls,
                tool_call_id,
            }
        })
        .collect()
}

fn redact_tool_arguments_json(raw_args: &str, redacted_any: &mut bool) -> String {
    if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(raw_args) {
        redact_json_value(&mut val, redacted_any);
        if let Ok(serialized) = serde_json::to_string(&val) {
            return redact_and_track(&serialized, redacted_any);
        }
    }
    redact_and_track(raw_args, redacted_any)
}

fn redact_json_value(value: &mut serde_json::Value, redacted_any: &mut bool) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if is_credential_key(k) {
                    if !matches!(v, serde_json::Value::Null) && v.as_str() != Some(REDACTED) {
                        *redacted_any = true;
                        *v = serde_json::Value::String(REDACTED.to_owned());
                    }
                } else {
                    redact_json_value(v, redacted_any);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_json_value(item, redacted_any);
            }
        }
        serde_json::Value::String(s) => {
            let cleaned = redact_secrets(s);
            if cleaned != *s {
                *redacted_any = true;
                *s = cleaned;
            }
        }
        _ => {}
    }
}

fn sha256_hex_lower(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("failed creating private directory {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
            .with_context(|| format!("failed setting 0700 on {}", dir.display()))?;
    }
    Ok(())
}

fn write_private_atomic_exact(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp_path = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut file = fs::File::create(&tmp_path)
        .with_context(|| format!("failed creating temp J2 export file {}", tmp_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("failed setting 0600 on {}", tmp_path.display()))?;
    }
    file.write_all(bytes)
        .with_context(|| format!("failed writing temp J2 export file {}", tmp_path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed syncing temp J2 export file {}", tmp_path.display()))?;
    fs::rename(&tmp_path, path).with_context(|| {
        format!(
            "failed atomically replacing {} with {}",
            path.display(),
            tmp_path.display()
        )
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn valid_dev_messages() -> Vec<PrxTrajectoryMessage> {
        vec![
            PrxTrajectoryMessage {
                role: "system".to_owned(),
                content: "You are a coding assistant.".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
            PrxTrajectoryMessage {
                role: "user".to_owned(),
                content: "Inspect Cargo.toml and fix the build.".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
            PrxTrajectoryMessage {
                role: "assistant".to_owned(),
                content: String::new(),
                tool_calls: vec![PrxTrajectoryToolCall {
                    id: "tc1".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: "{\"path\":\"Cargo.toml\"}".to_owned(),
                }],
                tool_call_id: None,
            },
            PrxTrajectoryMessage {
                role: "tool".to_owned(),
                content: "[package]\nname = \"demo\"".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: Some("tc1".to_owned()),
            },
            PrxTrajectoryMessage {
                role: "assistant".to_owned(),
                content: "Verified Cargo.toml and resolved the build issue.".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
        ]
    }

    fn make_candidate(sample_id: &str, group_id: &str, split: &str) -> J2TrajectoryCandidate {
        J2TrajectoryCandidate {
            sample_id: sample_id.to_owned(),
            repo_id: "openprx/prx".to_owned(),
            task_family: "code".to_owned(),
            group_id: group_id.to_owned(),
            time_bucket: "2026-12-14".to_owned(),
            split: split.to_owned(),
            approved: true,
            verified: true,
            messages: valid_dev_messages(),
            recovery_summary: None,
            metadata: BTreeMap::new(),
            interrupted: false,
            root_task: None,
            repo_commit: None,
            derived_from_patch: None,
        }
    }

    #[test]
    fn prx11_mixed_batch_deduplicates_redacts_secrets_blocks_blind_and_cross_split_leaks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secret_sk = "sk-live-syntheticsecret987654321";
        let secret_ghp = "ghp_syntheticgithubtoken1234567890";
        let secret_bearer = "tok_bearersecret_9988776655";

        let valid_approved = J2TrajectoryCandidate {
            recovery_summary: Some("Recovered file_edit via adjusted old_text".to_owned()),
            metadata: BTreeMap::from([("env".to_owned(), "dev".to_owned())]),
            ..make_candidate("s1", "g1", "dev")
        };

        // Duplicate sample_id of s1.
        let dup_sample_id = J2TrajectoryCandidate {
            sample_id: "s1".to_owned(),
            group_id: "g-dup-id".to_owned(),
            ..valid_approved.clone()
        };

        // Distinct sample_id but identical (repo_id, task_family, group_id, time_bucket) to s1.
        let dup_bucket = J2TrajectoryCandidate {
            sample_id: "s1-dup-bucket".to_owned(),
            ..valid_approved.clone()
        };

        // Approved dev sample containing synthetic secrets across content, tool_calls[].arguments,
        // recovery_summary, and metadata.
        let with_secrets = J2TrajectoryCandidate {
            messages: vec![
                PrxTrajectoryMessage {
                    role: "user".to_owned(),
                    content: format!("Debug auth failure using {secret_sk} and {secret_ghp}"),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                },
                PrxTrajectoryMessage {
                    role: "assistant".to_owned(),
                    content: String::new(),
                    tool_calls: vec![PrxTrajectoryToolCall {
                        id: "tc-auth".to_owned(),
                        name: "http_request".to_owned(),
                        arguments: serde_json::json!({
                            "url": "https://api.example.com/v1/check",
                            "authorization": format!("Bearer {secret_bearer}"),
                            "api_key": secret_sk,
                            "token": secret_ghp
                        })
                        .to_string(),
                    }],
                    tool_call_id: None,
                },
                PrxTrajectoryMessage {
                    role: "tool".to_owned(),
                    content: format!("HTTP 200 ok; Authorization: Bearer {secret_bearer}"),
                    tool_calls: Vec::new(),
                    tool_call_id: Some("tc-auth".to_owned()),
                },
                PrxTrajectoryMessage {
                    role: "assistant".to_owned(),
                    content: format!("Rotated key (removed {secret_sk} and {secret_ghp}) and verified."),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                },
            ],
            recovery_summary: Some(format!("Replaced raw token {secret_ghp} with SecretStore")),
            metadata: BTreeMap::from([("auth_header".to_owned(), format!("Bearer {secret_bearer}"))]),
            ..make_candidate("s2", "g2", "dev")
        };

        // Blind/holdout split samples (MUST NEVER be exported!).
        let blind_sample = make_candidate("s-blind", "g-overlap", "blind");
        let holdout_sample = make_candidate("s-holdout", "g-holdout", "holdout");
        let cross_split_collision = make_candidate("s-leak-dev", "g-overlap", "dev");
        let external_eval_collision = make_candidate("s-leak-external", "g-known-eval", "dev");

        // Structurally invalid sample (orphan tool_call_id).
        let orphan_tool = J2TrajectoryCandidate {
            messages: vec![
                PrxTrajectoryMessage {
                    role: "user".to_owned(),
                    content: "run check".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                },
                PrxTrajectoryMessage {
                    role: "tool".to_owned(),
                    content: "orphan output".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: Some("missing-call-id".to_owned()),
                },
                PrxTrajectoryMessage {
                    role: "assistant".to_owned(),
                    content: "done".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                },
            ],
            ..make_candidate("s-orphan", "g-orphan", "dev")
        };

        let candidates = vec![
            cross_split_collision, // intentionally placed BEFORE blind_sample to prove order-independence
            valid_approved,
            dup_sample_id,
            dup_bucket,
            with_secrets,
            blind_sample,
            holdout_sample,
            external_eval_collision,
            orphan_tool,
        ];

        let mut options = J2ExportOptions::default();
        options.forbidden_eval_group_ids.insert("g-known-eval".to_owned());

        let report = export_j2_trajectories(dir.path(), &candidates, &options).expect("export J2");

        // Exact reconciliation invariant.
        assert_eq!(report.total_candidates, candidates.len());
        assert_eq!(
            report.total_candidates,
            report.exported + report.deduplicated + report.rejected_blind_or_leak + report.rejected_invalid
        );
        assert_eq!(report.exported, 2);
        assert_eq!(report.deduplicated, 2);
        assert_eq!(report.rejected_blind_or_leak, 4);
        assert_eq!(report.rejected_invalid, 1);
        assert_eq!(report.redacted_count, 1);
        assert_eq!(report.exported_sample_ids, vec!["s1".to_owned(), "s2".to_owned()]);
        assert_eq!(report.exported_group_ids, vec!["g1".to_owned(), "g2".to_owned()]);
        assert_eq!(
            report.blocked_overlap_group_ids,
            vec!["g-known-eval".to_owned(), "g-overlap".to_owned()]
        );

        // Verify exact JSONL bytes match dataset_sha256 and contain ZERO plaintext secrets or blind samples.
        let jsonl_bytes = fs::read(&report.jsonl_path).expect("read dataset.jsonl");
        let actual_sha = sha256_hex_lower(&jsonl_bytes);
        assert_eq!(report.dataset_sha256, actual_sha);
        assert_eq!(actual_sha.len(), 64);

        let jsonl_text = String::from_utf8(jsonl_bytes).expect("utf8 jsonl");
        assert!(!jsonl_text.contains(secret_sk), "raw sk-live secret leaked!");
        assert!(!jsonl_text.contains(secret_ghp), "raw ghp_ secret leaked!");
        assert!(!jsonl_text.contains(secret_bearer), "raw bearer secret leaked!");
        assert!(!jsonl_text.contains("s-blind"), "blind sample leaked!");
        assert!(!jsonl_text.contains("s-holdout"), "holdout sample leaked!");
        assert!(!jsonl_text.contains("s-leak-dev"), "cross-split overlap sample leaked!");
        assert!(
            !jsonl_text.contains("s-leak-external"),
            "external eval overlap sample leaked!"
        );
        assert!(jsonl_text.contains(REDACTED));

        // Verify manifest.json matches 1:1 with exported JSONL and report.
        let manifest =
            verify_j2_export_bundle(&report.jsonl_path, &report.manifest_path).expect("verify exported bundle");
        assert_eq!(manifest.schema_version, PRX_TRAJECTORY_SCHEMA_V1);
        assert_eq!(manifest.split, "dev");
        assert_eq!(manifest.dataset_sha256, report.dataset_sha256);
        assert_eq!(manifest.sample_count, 2);
        assert_eq!(manifest.sample_ids, report.exported_sample_ids);
        assert_eq!(manifest.group_ids, report.exported_group_ids);
        assert!(chrono::DateTime::parse_from_rfc3339(&manifest.exported_at).is_ok());

        // Tampering with dataset.jsonl must fail manifest digest verification.
        let mut tampered = fs::read(&report.jsonl_path).expect("read jsonl");
        tampered.extend_from_slice(b" ");
        fs::write(&report.jsonl_path, tampered).expect("tamper jsonl");
        assert!(
            verify_j2_export_bundle(&report.jsonl_path, &report.manifest_path).is_err(),
            "tampered dataset.jsonl must fail SHA-256 verification"
        );
    }

    #[test]
    fn prx11_refuses_restricted_target_split_and_validates_j2_message_invariants() {
        let dir = tempfile::tempdir().expect("tempdir");
        for bad_split in ["blind", "eval", "holdout", "test", "val"] {
            let options = J2ExportOptions {
                target_split: bad_split.to_owned(),
                ..J2ExportOptions::default()
            };
            assert!(
                export_j2_trajectories(dir.path(), &[], &options).is_err(),
                "must refuse target_split={bad_split}"
            );
        }

        // Misplaced system role fails validation.
        assert_eq!(
            validate_j2_messages(&[
                PrxTrajectoryMessage {
                    role: "user".to_owned(),
                    content: "hi".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                },
                PrxTrajectoryMessage {
                    role: "system".to_owned(),
                    content: "late system".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                },
                PrxTrajectoryMessage {
                    role: "assistant".to_owned(),
                    content: "ok".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                },
            ]),
            Err("misplaced_system_role")
        );

        // Missing user message fails validation.
        assert_eq!(
            validate_j2_messages(&[PrxTrajectoryMessage {
                role: "assistant".to_owned(),
                content: "only assistant".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            }]),
            Err("missing_user_message")
        );

        // Missing assistant supervision fails validation.
        assert_eq!(
            validate_j2_messages(&[PrxTrajectoryMessage {
                role: "user".to_owned(),
                content: "only user".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            }]),
            Err("no_assistant_supervision")
        );
    }

    #[test]
    fn prx135_r08_tool_closure_state_machine_enforces_exact_one_to_one_matching() {
        let user = PrxTrajectoryMessage {
            role: "user".to_owned(),
            content: "check files".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        };
        let call_two = PrxTrajectoryMessage {
            role: "assistant".to_owned(),
            content: String::new(),
            tool_calls: vec![
                PrxTrajectoryToolCall {
                    id: "tc1".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: "{}".to_owned(),
                },
                PrxTrajectoryToolCall {
                    id: "tc2".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: "{}".to_owned(),
                },
            ],
            tool_call_id: None,
        };
        let tool_1 = PrxTrajectoryMessage {
            role: "tool".to_owned(),
            content: "ok1".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: Some("tc1".to_owned()),
        };
        let tool_2 = PrxTrajectoryMessage {
            role: "tool".to_owned(),
            content: "ok2".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: Some("tc2".to_owned()),
        };
        let final_assistant = PrxTrajectoryMessage {
            role: "assistant".to_owned(),
            content: "done".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        };

        // Valid parallel 1-to-1 closure (out-of-order tool results allowed as long as all close before next turn).
        assert_eq!(
            validate_j2_messages(&[
                user.clone(),
                call_two.clone(),
                tool_2.clone(),
                tool_1.clone(),
                final_assistant.clone()
            ]),
            Ok(())
        );

        // Dangling tool call before next assistant turn (tc2 never closed).
        assert_eq!(
            validate_j2_messages(&[user.clone(), call_two.clone(), tool_1.clone(), final_assistant.clone()]),
            Err("dangling_tool_call")
        );

        // Dangling tool call at end of trajectory.
        assert_eq!(
            validate_j2_messages(&[user.clone(), call_two.clone(), tool_1.clone()]),
            Err("dangling_tool_call")
        );

        // Dangling tool call before next user message.
        assert_eq!(
            validate_j2_messages(&[user.clone(), call_two.clone(), user.clone(), final_assistant.clone()]),
            Err("dangling_tool_call")
        );

        // Duplicate tool result for the same tool_call_id.
        assert_eq!(
            validate_j2_messages(&[
                user.clone(),
                call_two,
                tool_1.clone(),
                tool_1,
                tool_2,
                final_assistant.clone()
            ]),
            Err("duplicate_tool_result")
        );

        // Duplicate tool_call_id emitted in a later assistant turn.
        let single_call = PrxTrajectoryMessage {
            role: "assistant".to_owned(),
            content: String::new(),
            tool_calls: vec![PrxTrajectoryToolCall {
                id: "tc-dup".to_owned(),
                name: "read_file".to_owned(),
                arguments: "{}".to_owned(),
            }],
            tool_call_id: None,
        };
        let single_tool = PrxTrajectoryMessage {
            role: "tool".to_owned(),
            content: "ok".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: Some("tc-dup".to_owned()),
        };
        assert_eq!(
            validate_j2_messages(&[
                user,
                single_call.clone(),
                single_tool.clone(),
                single_call,
                single_tool,
                final_assistant
            ]),
            Err("duplicate_tool_call_id")
        );
    }

    #[test]
    fn prx135_interrupted_and_dangling_trajectories_route_to_diagnostics_and_never_enter_dataset() {
        let dir_pool = tempfile::tempdir().expect("tempdir pool");
        let dir_nopool = tempfile::tempdir().expect("tempdir nopool");
        let secret_sk = "sk-live-interruptedsecret123456789";

        let clean = make_candidate("s-clean", "g-clean", "dev");

        let mut interrupted = make_candidate("s-interrupted", "g-int", "dev");
        interrupted.interrupted = true;
        interrupted.messages[1].content = format!("aborted while checking {secret_sk}");

        let mut dangling = make_candidate("s-dangling", "g-dang", "dev");
        dangling.messages = vec![
            PrxTrajectoryMessage {
                role: "user".to_owned(),
                content: "run tool".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
            PrxTrajectoryMessage {
                role: "assistant".to_owned(),
                content: String::new(),
                tool_calls: vec![PrxTrajectoryToolCall {
                    id: "tc-open".to_owned(),
                    name: "shell".to_owned(),
                    arguments: format!("{{\"cmd\":\"echo {secret_sk}\"}}"),
                }],
                tool_call_id: None,
            },
        ];

        let batch = vec![clean, interrupted, dangling];

        // With emit_diagnostics_pool=true -> routed to diagnostics.jsonl with redaction.
        let pool_opts = J2ExportOptions {
            emit_diagnostics_pool: true,
            ..J2ExportOptions::default()
        };
        let pool_rep = export_j2_trajectories(dir_pool.path(), &batch, &pool_opts).expect("export with pool");
        assert_eq!(pool_rep.exported, 1);
        assert_eq!(pool_rep.routed_to_diagnostics, 2);
        assert_eq!(pool_rep.rejected_invalid, 0);
        assert_eq!(
            pool_rep.total_candidates,
            pool_rep.exported
                + pool_rep.deduplicated
                + pool_rep.rejected_blind_or_leak
                + pool_rep.rejected_invalid
                + pool_rep.routed_to_diagnostics
        );
        let dataset_text = fs::read_to_string(&pool_rep.jsonl_path).expect("read dataset");
        assert!(!dataset_text.contains("s-interrupted"));
        assert!(!dataset_text.contains("s-dangling"));

        let diag_path = pool_rep.diagnostics_path.as_ref().expect("diagnostics_path");
        let diag_raw = fs::read_to_string(diag_path).expect("read diagnostics");
        assert!(!diag_raw.contains(secret_sk), "secret leaked into diagnostics.jsonl");
        let diag_rows: Vec<J2DiagnosticSample> =
            crate::self_system::evolution::tv_contracts::parse_strict_jsonl_file(diag_path).expect("parse diagnostics");
        assert_eq!(diag_rows.len(), 2);
        assert_eq!(diag_rows[0].diagnostic_reason, "interrupted_trajectory");
        assert!(diag_rows[0].interrupted);
        assert_eq!(diag_rows[1].diagnostic_reason, "dangling_tool_call");
        assert!(!diag_rows[1].interrupted);

        // With emit_diagnostics_pool=false -> counted in rejected_invalid, still excluded from dataset.jsonl.
        let nopool_rep =
            export_j2_trajectories(dir_nopool.path(), &batch, &J2ExportOptions::default()).expect("export nopool");
        assert_eq!(nopool_rep.exported, 1);
        assert_eq!(nopool_rep.routed_to_diagnostics, 0);
        assert_eq!(nopool_rep.rejected_invalid, 2);
        assert_eq!(nopool_rep.diagnostics_path, None);
    }

    #[test]
    fn prx135_strict_v21_splits_blocks_dev_and_cross_split_digests_and_emits_split_registry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let commit_hex = "0123456789abcdef0123456789abcdef01234567";

        // Strict v2.1 refuses target_split="dev".
        let bad_opts = J2ExportOptions {
            target_split: "dev".to_owned(),
            strict_v2_1_splits: true,
            ..J2ExportOptions::default()
        };
        assert!(export_j2_trajectories(dir.path(), &[], &bad_opts).is_err());

        // Train candidate that matches a sealed_test candidate only via normalized_task_digest
        // (placed BEFORE sealed_test to prove order-independent blocking).
        let mut leaky_train = make_candidate("s-train-leak", "g-train-leak", "train");
        leaky_train.root_task = Some("FIX   NULL\tDEREF   IN   PARSER".to_owned());
        leaky_train.repo_commit = Some(commit_hex.to_owned());

        let mut sealed_eval = make_candidate("s-sealed", "g-sealed", "sealed_test");
        sealed_eval.root_task = Some("Fix  null   deref\nin parser".to_owned());

        let mut val_eval = make_candidate("s-val", "g-val-overlap", "validation");
        val_eval.root_task = Some("Distinct validation task".to_owned());

        let mut group_leak_train = make_candidate("s-train-group-leak", "G-VAL-OVERLAP", "train");
        group_leak_train.root_task = Some("Unrelated task".to_owned());
        group_leak_train.repo_commit = Some(commit_hex.to_owned());

        let dev_disallowed = make_candidate("s-dev-old", "g-dev-old", "dev");

        let mut good_train = make_candidate("s-train-ok", "g-train-ok", "train");
        good_train.root_task = Some("Refactor retry backoff loop".to_owned());
        good_train.repo_commit = Some(commit_hex.to_owned());

        let opts = J2ExportOptions {
            target_split: "train".to_owned(),
            strict_v2_1_splits: true,
            emit_split_registry: true,
            ..J2ExportOptions::default()
        };

        let batch = vec![
            leaky_train,
            group_leak_train,
            dev_disallowed,
            good_train.clone(),
            sealed_eval,
            val_eval,
        ];
        let rep = export_j2_trajectories(dir.path(), &batch, &opts).expect("strict v2.1 export");
        assert_eq!(rep.exported, 1);
        assert_eq!(rep.exported_sample_ids, vec!["s-train-ok".to_owned()]);
        assert_eq!(rep.rejected_blind_or_leak, 5);
        assert!(
            rep.issues
                .iter()
                .any(|i| i.sample_id.as_deref() == Some("s-dev-old") && i.reason == "ambiguous_dev_split_disallowed")
        );
        assert!(
            rep.issues
                .iter()
                .any(|i| i.sample_id.as_deref() == Some("s-train-leak") && i.reason == "cross_split_task_leakage")
        );

        let reg_path = rep.split_registry_path.as_ref().expect("split_registry_path");
        let entries: Vec<TvSplitRegistryEntryV1> =
            crate::self_system::evolution::tv_contracts::parse_strict_jsonl_file(reg_path)
                .expect("parse split_registry.jsonl");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].schema_version, SCHEMA_SPLIT_REGISTRY_V1);
        assert_eq!(entries[0].split, TvSplitKind::Train);
        assert_eq!(entries[0].repo_commit, commit_hex);
        assert!(validate_split_registry_entries(&entries).is_ok());

        // Missing 40-hex repo_commit when emit_split_registry=true must fail closed.
        let mut no_commit = good_train;
        no_commit.repo_commit = None;
        let bad_dir = tempfile::tempdir().expect("tempdir bad");
        assert!(export_j2_trajectories(bad_dir.path(), &[no_commit], &opts).is_err());

        // Legacy JSON deserialization of J2TrajectoryCandidate without new v2.1 fields must succeed.
        let legacy_json = serde_json::json!({
            "sample_id": "s-legacy",
            "task_family": "code",
            "group_id": "g-legacy",
            "split": "dev",
            "approved": true,
            "verified": true,
            "messages": valid_dev_messages()
        });
        let parsed: J2TrajectoryCandidate = serde_json::from_value(legacy_json).expect("legacy json deserialize");
        assert!(!parsed.interrupted);
        assert_eq!(parsed.root_task, None);
    }
}
