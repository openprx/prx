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
}

/// Configuration controlling J2 trajectory export split approval and leakage protection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct J2ExportOptions {
    /// Target split recorded in `manifest.json` (`"dev"` by default; `"train"` also permitted).
    pub target_split: String,
    /// When `true`, explicitly approved `"train"` samples are also accepted alongside `"dev"`.
    pub allow_train_split: bool,
    /// Known `group_id`s from `eval` / `blind` / `holdout` / `test` / `val` splits that must
    /// never be exported to `dev`/`train`.
    pub forbidden_eval_group_ids: BTreeSet<String>,
}

impl Default for J2ExportOptions {
    fn default() -> Self {
        Self {
            target_split: "dev".to_owned(),
            allow_train_split: false,
            forbidden_eval_group_ids: BTreeSet::new(),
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
/// Satisfies `total_candidates == exported + deduplicated + rejected_blind_or_leak + rejected_invalid`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct J2ExportReport {
    pub schema_version: String,
    pub split: String,
    pub total_candidates: usize,
    pub exported: usize,
    pub deduplicated: usize,
    pub rejected_blind_or_leak: usize,
    pub rejected_invalid: usize,
    pub redacted_count: usize,
    pub exported_sample_ids: Vec<String>,
    pub exported_group_ids: Vec<String>,
    pub blocked_overlap_group_ids: Vec<String>,
    pub issues: Vec<J2ExportIssue>,
    pub dataset_sha256: String,
    pub jsonl_path: PathBuf,
    pub manifest_path: PathBuf,
}

/// Export approved, verified, secret-redacted `prx-trajectory-v1` dev samples into an atomic
/// `dataset.jsonl` + `manifest.json` bundle under `output_dir`.
pub fn export_j2_trajectories(
    output_dir: &Path,
    candidates: &[J2TrajectoryCandidate],
    options: &J2ExportOptions,
) -> Result<J2ExportReport> {
    let target_split = options.target_split.trim().to_ascii_lowercase();
    if !is_training_split(&target_split) {
        bail!(
            "refusing J2 export for disallowed target split `{}` (only `dev` or `train` permitted)",
            options.target_split
        );
    }

    // Pass 1: collect every `group_id` that ever appears in a restricted eval/blind/holdout
    // split (either in this batch or in `options.forbidden_eval_group_ids`) so cross-split
    // leakage is impossible regardless of candidate order.
    let mut forbidden_eval_groups: BTreeSet<String> = options
        .forbidden_eval_group_ids
        .iter()
        .map(|g| g.trim().to_owned())
        .filter(|g| !g.is_empty())
        .collect();
    for candidate in candidates {
        let split = candidate.split.trim().to_ascii_lowercase();
        let group = candidate.group_id.trim();
        if is_restricted_eval_split(&split) && !group.is_empty() {
            forbidden_eval_groups.insert(group.to_owned());
        }
    }

    let mut exported_samples: Vec<PrxTrajectorySample> = Vec::new();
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
    let mut redacted_count = 0usize;

    // Pass 2: screen, redact, validate, and deduplicate each candidate.
    for candidate in candidates {
        let raw_sample_id = candidate.sample_id.trim();
        let raw_group_id = candidate.group_id.trim();
        let raw_task_family = candidate.task_family.trim();
        let raw_repo_id = candidate.repo_id.trim();
        let raw_time_bucket = candidate.time_bucket.trim();
        let split = candidate.split.trim().to_ascii_lowercase();

        let issue_sid = (!raw_sample_id.is_empty()).then(|| raw_sample_id.to_owned());
        let issue_gid = (!raw_group_id.is_empty()).then(|| raw_group_id.to_owned());

        // 1. Strict blind/eval/holdout quarantine.
        if is_restricted_eval_split(&split) {
            rejected_blind_or_leak = rejected_blind_or_leak.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: issue_sid,
                group_id: issue_gid,
                reason: "disallowed_blind_or_eval_split".to_owned(),
            });
            continue;
        }

        if split != "dev" && !(options.allow_train_split && split == "train") {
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

        // 2. Cross-split `group_id` leakage barrier.
        if !raw_group_id.is_empty() && forbidden_eval_groups.contains(raw_group_id) {
            rejected_blind_or_leak = rejected_blind_or_leak.saturating_add(1);
            blocked_overlap_groups.insert(raw_group_id.to_owned());
            issues.push(J2ExportIssue {
                sample_id: issue_sid,
                group_id: issue_gid,
                reason: "cross_split_group_leakage".to_owned(),
            });
            continue;
        }

        // 3. Approval & verification gate.
        if !candidate.approved || !candidate.verified {
            rejected_invalid = rejected_invalid.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: issue_sid,
                group_id: issue_gid,
                reason: if !candidate.approved {
                    "unapproved_trajectory".to_owned()
                } else {
                    "unverified_trajectory".to_owned()
                },
            });
            continue;
        }

        // 4. Required metadata check.
        if raw_sample_id.is_empty() || raw_task_family.is_empty() || raw_group_id.is_empty() {
            rejected_invalid = rejected_invalid.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: issue_sid,
                group_id: issue_gid,
                reason: "missing_required_metadata".to_owned(),
            });
            continue;
        }

        // 5. Redact all secrets across messages, tool_calls[].arguments, metadata, and recovery summaries.
        let mut had_redaction = false;
        let sample_id = redact_and_track(raw_sample_id, &mut had_redaction);
        let task_family = redact_and_track(raw_task_family, &mut had_redaction);
        let group_id = redact_and_track(raw_group_id, &mut had_redaction);
        let repo_id = redact_and_track(raw_repo_id, &mut had_redaction);
        let time_bucket = redact_and_track(raw_time_bucket, &mut had_redaction);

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

        // 6. Validate every `tv-train ingest` J2 structural invariant before dedup or writing.
        if let Err(reason) = validate_j2_messages(&redacted_messages) {
            rejected_invalid = rejected_invalid.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: Some(sample_id),
                group_id: Some(group_id),
                reason: reason.to_owned(),
            });
            continue;
        }

        // 7. Deterministic deduplication by `sample_id` AND by `(repo_id, task_family, group_id, time_bucket)`.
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
        if seen_bucket_keys.contains(&bucket_key) {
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
            split,
            messages: redacted_messages,
        };

        // 8. Final zero-secret-leak verification on serialized JSONL line.
        let serialized_check = serde_json::to_string(&sample).context("failed serializing J2 trajectory sample")?;
        if redact_secrets(&serialized_check) != serialized_check {
            rejected_invalid = rejected_invalid.saturating_add(1);
            issues.push(J2ExportIssue {
                sample_id: Some(sample_id),
                group_id: Some(group_id),
                reason: "post_redaction_secret_detected".to_owned(),
            });
            continue;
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

    // Build exact JSONL bytes and compute SHA-256 over the exact persisted file bytes.
    let mut jsonl_bytes = Vec::new();
    for sample in &exported_samples {
        let line = serde_json::to_string(sample).context("failed serializing J2 trajectory sample")?;
        jsonl_bytes.extend_from_slice(line.as_bytes());
        jsonl_bytes.push(b'\n');
    }
    let dataset_sha256 = sha256_hex_lower(&jsonl_bytes);

    ensure_private_dir(output_dir)?;
    let jsonl_path = output_dir.join("dataset.jsonl");
    let manifest_path = output_dir.join("manifest.json");

    write_private_atomic_exact(&jsonl_path, &jsonl_bytes)?;

    let manifest = PrxTrajectoryManifest {
        schema_version: PRX_TRAJECTORY_SCHEMA_V1.to_owned(),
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
        redacted_count,
        exported_sample_ids,
        exported_group_ids,
        blocked_overlap_group_ids: blocked_overlap_groups.into_iter().collect(),
        issues,
        dataset_sha256,
        jsonl_path,
        manifest_path,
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

/// Validate a trajectory's `messages` against every `tv-train ingest` J2 structural invariant.
pub fn validate_j2_messages(messages: &[PrxTrajectoryMessage]) -> std::result::Result<(), &'static str> {
    if messages.is_empty() {
        return Err("missing_messages");
    }

    let mut emitted_call_ids = BTreeSet::new();
    let mut has_user = false;
    let mut has_assistant_target = false;

    for (idx, msg) in messages.iter().enumerate() {
        match msg.role.as_str() {
            "system" => {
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
                if !msg.tool_calls.is_empty() {
                    return Err("non_assistant_tool_calls");
                }
                if msg.tool_call_id.is_some() {
                    return Err("unexpected_tool_call_id");
                }
                has_user = true;
            }
            "assistant" => {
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
            }
            _ => return Err("invalid_role"),
        }
    }

    if !has_user {
        return Err("missing_user_message");
    }
    if !has_assistant_target {
        return Err("no_assistant_supervision");
    }
    Ok(())
}

fn is_training_split(split: &str) -> bool {
    matches!(split, "dev" | "train")
}

fn is_restricted_eval_split(split: &str) -> bool {
    matches!(split, "blind" | "eval" | "holdout" | "test" | "val")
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

    #[test]
    fn prx11_mixed_batch_deduplicates_redacts_secrets_blocks_blind_and_cross_split_leaks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secret_sk = "sk-live-syntheticsecret987654321";
        let secret_ghp = "ghp_syntheticgithubtoken1234567890";
        let secret_bearer = "tok_bearersecret_9988776655";

        let valid_approved = J2TrajectoryCandidate {
            sample_id: "s1".to_owned(),
            repo_id: "openprx/prx".to_owned(),
            task_family: "code".to_owned(),
            group_id: "g1".to_owned(),
            time_bucket: "2026-12-14".to_owned(),
            split: "dev".to_owned(),
            approved: true,
            verified: true,
            messages: valid_dev_messages(),
            recovery_summary: Some("Recovered file_edit via adjusted old_text".to_owned()),
            metadata: BTreeMap::from([("env".to_owned(), "dev".to_owned())]),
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
            sample_id: "s2".to_owned(),
            repo_id: "openprx/prx".to_owned(),
            task_family: "code".to_owned(),
            group_id: "g2".to_owned(),
            time_bucket: "2026-12-14".to_owned(),
            split: "dev".to_owned(),
            approved: true,
            verified: true,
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
        };

        // Blind/holdout split samples (MUST NEVER be exported!).
        let blind_sample = J2TrajectoryCandidate {
            sample_id: "s-blind".to_owned(),
            repo_id: "openprx/prx".to_owned(),
            task_family: "code".to_owned(),
            group_id: "g-overlap".to_owned(),
            time_bucket: "2026-12-14".to_owned(),
            split: "blind".to_owned(),
            approved: true,
            verified: true,
            messages: valid_dev_messages(),
            recovery_summary: None,
            metadata: BTreeMap::new(),
        };

        let holdout_sample = J2TrajectoryCandidate {
            sample_id: "s-holdout".to_owned(),
            repo_id: "openprx/prx".to_owned(),
            task_family: "code".to_owned(),
            group_id: "g-holdout".to_owned(),
            time_bucket: "2026-12-14".to_owned(),
            split: "holdout".to_owned(),
            approved: true,
            verified: true,
            messages: valid_dev_messages(),
            recovery_summary: None,
            metadata: BTreeMap::new(),
        };

        // Dev sample whose group_id collides with `blind_sample` (`g-overlap`) -> MUST BE REFUSED!
        let cross_split_collision = J2TrajectoryCandidate {
            sample_id: "s-leak-dev".to_owned(),
            repo_id: "openprx/prx".to_owned(),
            task_family: "code".to_owned(),
            group_id: "g-overlap".to_owned(),
            time_bucket: "2026-12-14".to_owned(),
            split: "dev".to_owned(),
            approved: true,
            verified: true,
            messages: valid_dev_messages(),
            recovery_summary: None,
            metadata: BTreeMap::new(),
        };

        // Dev sample colliding with caller-provided `forbidden_eval_group_ids`.
        let external_eval_collision = J2TrajectoryCandidate {
            sample_id: "s-leak-external".to_owned(),
            repo_id: "openprx/prx".to_owned(),
            task_family: "code".to_owned(),
            group_id: "g-known-eval".to_owned(),
            time_bucket: "2026-12-14".to_owned(),
            split: "dev".to_owned(),
            approved: true,
            verified: true,
            messages: valid_dev_messages(),
            recovery_summary: None,
            metadata: BTreeMap::new(),
        };

        // Structurally invalid sample (orphan tool_call_id).
        let orphan_tool = J2TrajectoryCandidate {
            sample_id: "s-orphan".to_owned(),
            repo_id: "openprx/prx".to_owned(),
            task_family: "code".to_owned(),
            group_id: "g-orphan".to_owned(),
            time_bucket: "2026-12-14".to_owned(),
            split: "dev".to_owned(),
            approved: true,
            verified: true,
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
            recovery_summary: None,
            metadata: BTreeMap::new(),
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
}
