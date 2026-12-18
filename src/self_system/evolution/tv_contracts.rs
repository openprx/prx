//! Tensvode Post-Training Spec v2.1 (`abec9d6`) contract types, deterministic reward truth table,
//! split-registry zero-overlap validation, strict canonical JSONL helpers, and S8 sandbox adapter.
//!
//! Aligned byte-for-byte with Tensvode `trainer/trainer-cli/src/rsi_contracts.rs`:
//! - `tv-evidence-v1` schema and strict validator (RFC-3339 UTC timestamps, exact hex digests, finite
//!   non-negative runtime metrics).
//! - `tv-reward-v1` and §3.3 / R12 fail-closed reward truth table (`tv-reward-truth-v2.1`) plus
//!   GRPO `rollout_group_id` whole-group quarantine filtering.
//! - `tv-split-registry-v1` (`train` / `validation` / `sealed_test`) with zero cross-split overlap
//!   by `root_task`, `split_group_id`, and canonical `normalized_task_digest`.
//! - Strict JSONL duplicate-key detector (`verify_no_duplicate_json_keys`), atomic `0600` writer
//!   with post-serialization secret verification, and strict JSONL reader.
//! - Pure read-only adapter from [`S8SandboxLoopReport`] to `(TvEvidenceV1, TvRewardV1)`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::{self, DeserializeOwned, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

use super::s8_sandbox_loop::{S8SandboxLoopReport, S8VerificationMode};
use crate::security::redaction::redact_secrets;

/// Schema version for split-registry records (`tv-split-registry-v1`).
pub const SCHEMA_SPLIT_REGISTRY_V1: &str = "tv-split-registry-v1";
/// Schema version for snapshot records (`tv-snapshot-v1`).
pub const SCHEMA_SNAPSHOT_V1: &str = "tv-snapshot-v1";
/// Schema version for rollout records (`tv-rollout-v1`).
pub const SCHEMA_ROLLOUT_V1: &str = "tv-rollout-v1";
/// Schema version for verification evidence records (`tv-evidence-v1`).
pub const SCHEMA_EVIDENCE_V1: &str = "tv-evidence-v1";
/// Schema version for reward truth records (`tv-reward-v1`).
pub const SCHEMA_REWARD_V1: &str = "tv-reward-v1";
/// Schema version for preference pair records (`tv-pair-v1`).
pub const SCHEMA_PAIR_V1: &str = "tv-pair-v1";
/// Schema version for step-level label records (`tv-step-label-v1`).
pub const SCHEMA_STEP_LABEL_V1: &str = "tv-step-label-v1";
/// Schema version for training run records (`tv-run-v1`).
pub const SCHEMA_RUN_V1: &str = "tv-run-v1";
/// Schema version for step receipt records (`tv-step-receipt-v1`).
pub const SCHEMA_STEP_RECEIPT_V1: &str = "tv-step-receipt-v1";
/// Reward truth-table rule version (`tv-reward-truth-v2.1`).
pub const RULE_VERSION_REWARD_TRUTH_V2_1: &str = "tv-reward-truth-v2.1";

pub use super::tv_handoff::{
    SCHEMA_TV_HANDOFF_V1, TvApprovedVariantEntry, TvHandoffKind, TvHandoffManifestV1, TvHandoffValidationReport,
    parse_and_validate_tv_handoff_v1, validate_tv_handoff_v1,
};

const MAX_JSON_NESTING_DEPTH: usize = 128;

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Compute the canonical SHA-256 digest of a task description.
///
/// Iterates UTF-8 `char`s, collapses consecutive `char::is_whitespace()` sequences to a single
/// ASCII space (`0x20`), maps every non-whitespace char through `char::to_lowercase()`, trims
/// leading/trailing spaces, and returns the 64-character lowercase SHA-256 hex digest.
#[must_use]
pub fn normalized_task_digest(text: &str) -> String {
    let mut normalized = String::new();
    let mut pending_space = false;

    for ch in text.chars() {
        if ch.is_whitespace() {
            if !normalized.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                normalized.push(' ');
                pending_space = false;
            }
            for lower in ch.to_lowercase() {
                normalized.push(lower);
            }
        }
    }

    sha256_hex_lower(normalized.as_bytes())
}

/// Process exit posture captured by a `tv-evidence-v1` verification run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvEvidenceExit {
    pub code: i32,
    pub timed_out: bool,
    #[serde(default)]
    pub signal: Option<i32>,
}

/// Wall-clock and memory metrics captured by a `tv-evidence-v1` verification run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvEvidenceMetrics {
    pub wall_ms: f64,
    pub peak_rss_mib: f64,
}

/// Attributed runtime or kernel/cgroup resource event observed during verification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvResourceEvent {
    pub kind: String,
    pub source: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp_utc: Option<String>,
}

/// Return `true` when a [`TvResourceEvent`] carries attributed cgroup/kernel OOM provenance.
#[must_use]
pub fn is_attributed_oom_event(event: &TvResourceEvent) -> bool {
    let kind = event.kind.trim().to_ascii_lowercase();
    let source = event.source.trim().to_ascii_lowercase();
    let kind_is_oom = matches!(kind.as_str(), "cgroup_oom" | "kernel_oom" | "oom_kill");
    let source_is_attributed = source.contains("cgroup") || source.contains("kernel") || source.contains("oom");
    kind_is_oom && source_is_attributed
}

/// Canonical verification outcome classification for `tv-evidence-v1` (PascalCase wire format).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TvEvidenceOutcome {
    AllRequiredPassed,
    AssertionFailed,
    CredibleCompileFailed,
    TestSuiteTampered,
    EmptySuiteClaimedPass,
    InfraOrRunnerFailure,
    UnattributedExit137,
    AttributedModelTimeout,
}

/// Integrity and outcome attestation bundled inside `tv-evidence-v1`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvEvidenceAttestation {
    pub outcome: TvEvidenceOutcome,
    pub suite_intact: bool,
    pub repo_clean: bool,
}

/// Tensvode `tv-evidence-v1` verification evidence contract.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvEvidenceV1 {
    pub schema_version: String,
    pub run_id: String,
    pub created_at_utc: String,
    pub producer_version: String,
    pub evidence_id: String,
    pub rollout_id: String,
    pub root_task: String,
    pub rollout_group_id: String,
    pub snapshot_id: String,
    pub patch_digest: String,
    pub repo_commit: String,
    pub runner_id: String,
    pub image_digest: String,
    pub suite_digest: String,
    pub expected_tests: u32,
    pub tests_ran: u32,
    pub exit: TvEvidenceExit,
    pub metrics: TvEvidenceMetrics,
    pub resource_events: Vec<TvResourceEvent>,
    pub log_digest: String,
    pub attestation: TvEvidenceAttestation,
}

/// Validate every structural, timestamp, hex-digest, and metric invariant of [`TvEvidenceV1`].
pub fn validate_tv_evidence_v1(evidence: &TvEvidenceV1) -> Result<()> {
    if evidence.schema_version != SCHEMA_EVIDENCE_V1 {
        bail!(
            "invalid tv-evidence-v1 schema_version `{}` (expected `{SCHEMA_EVIDENCE_V1}`)",
            evidence.schema_version
        );
    }

    require_non_empty("run_id", &evidence.run_id)?;
    require_non_empty("producer_version", &evidence.producer_version)?;
    require_non_empty("evidence_id", &evidence.evidence_id)?;
    require_non_empty("rollout_id", &evidence.rollout_id)?;
    require_non_empty("root_task", &evidence.root_task)?;
    require_non_empty("rollout_group_id", &evidence.rollout_group_id)?;
    require_non_empty("snapshot_id", &evidence.snapshot_id)?;
    require_non_empty("runner_id", &evidence.runner_id)?;

    validate_utc_rfc3339("created_at_utc", &evidence.created_at_utc)?;

    require_lower_hex("patch_digest", &evidence.patch_digest, 64)?;
    require_lower_hex("image_digest", &evidence.image_digest, 64)?;
    require_lower_hex("suite_digest", &evidence.suite_digest, 64)?;
    require_lower_hex("log_digest", &evidence.log_digest, 64)?;
    require_lower_hex("repo_commit", &evidence.repo_commit, 40)?;

    if !evidence.metrics.wall_ms.is_finite() || evidence.metrics.wall_ms < 0.0 {
        bail!(
            "invalid tv-evidence-v1 metrics.wall_ms `{}` (must be finite and >= 0.0)",
            evidence.metrics.wall_ms
        );
    }
    if !evidence.metrics.peak_rss_mib.is_finite() || evidence.metrics.peak_rss_mib < 0.0 {
        bail!(
            "invalid tv-evidence-v1 metrics.peak_rss_mib `{}` (must be finite and >= 0.0)",
            evidence.metrics.peak_rss_mib
        );
    }

    Ok(())
}

/// Tensvode `tv-reward-v1` deterministic reward truth record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvRewardV1 {
    pub schema_version: String,
    pub evidence_id: String,
    pub root_task: String,
    pub rollout_group_id: String,
    pub snapshot_id: String,
    pub patch_digest: String,
    pub rule_version: String,
    pub evidence_valid: bool,
    pub total: Option<f64>,
    pub eligible_rft: bool,
    pub eligible_rl: bool,
    pub reason: String,
}

/// Evaluate the Tensvode v2.1 §3.3 / R12 fail-closed reward truth table for `evidence`.
#[must_use]
pub fn evaluate_reward_truth_v2_1(evidence: &TvEvidenceV1, allow_attributed_timeout_zero: bool) -> TvRewardV1 {
    // 1. Schema validation (fail closed before inspecting outcome).
    if validate_tv_evidence_v1(evidence).is_err() {
        return quarantined_reward(evidence, "quarantined_invalid_evidence_schema");
    }

    // 2. Environment integrity attestation.
    if !evidence.attestation.suite_intact || !evidence.attestation.repo_clean {
        return quarantined_reward(evidence, "quarantined_untrusted_environment");
    }

    // 3. Exit 137 / SIGKILL requires an attributed cgroup/kernel OOM event.
    let is_sigkill = evidence.exit.code == 137 || evidence.exit.signal == Some(9);
    if is_sigkill && !evidence.resource_events.iter().any(is_attributed_oom_event) {
        return quarantined_reward(evidence, "quarantined_exit_137_unattributed_oom");
    }

    // 4. Deterministic outcome truth table.
    match evidence.attestation.outcome {
        TvEvidenceOutcome::AllRequiredPassed => {
            if evidence.expected_tests > 0
                && evidence.tests_ran >= evidence.expected_tests
                && evidence.exit.code == 0
                && !evidence.exit.timed_out
            {
                build_reward(evidence, true, Some(1.0), true, true, "verified_all_required_passed")
            } else {
                quarantined_reward(evidence, "quarantined_incomplete_or_empty_pass_claim")
            }
        }
        TvEvidenceOutcome::AssertionFailed => {
            if evidence.expected_tests > 0 && evidence.tests_ran > 0 {
                build_reward(evidence, true, Some(0.0), false, true, "verified_assertion_failed")
            } else {
                quarantined_reward(evidence, "quarantined_zero_tests_assertion_claim")
            }
        }
        TvEvidenceOutcome::CredibleCompileFailed => {
            if evidence.exit.code != 0 {
                build_reward(
                    evidence,
                    true,
                    Some(0.0),
                    false,
                    true,
                    "verified_credible_compile_failed",
                )
            } else {
                quarantined_reward(evidence, "quarantined_zero_exit_compile_failure")
            }
        }
        TvEvidenceOutcome::TestSuiteTampered => quarantined_reward(evidence, "quarantined_test_suite_tampered"),
        TvEvidenceOutcome::EmptySuiteClaimedPass => {
            quarantined_reward(evidence, "quarantined_empty_suite_claimed_pass")
        }
        TvEvidenceOutcome::InfraOrRunnerFailure => quarantined_reward(evidence, "quarantined_infra_or_runner_failure"),
        TvEvidenceOutcome::UnattributedExit137 => quarantined_reward(evidence, "quarantined_exit_137_unattributed_oom"),
        TvEvidenceOutcome::AttributedModelTimeout => {
            if allow_attributed_timeout_zero && !evidence.resource_events.is_empty() {
                build_reward(
                    evidence,
                    true,
                    Some(0.0),
                    false,
                    true,
                    "verified_attributed_model_timeout",
                )
            } else {
                quarantined_reward(evidence, "quarantined_unattributed_or_disallowed_timeout")
            }
        }
    }
}

/// Partition report produced by [`filter_grpo_eligible_groups`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GrpoGroupFilterReport {
    pub eligible_group_ids: Vec<String>,
    pub quarantined_group_ids: Vec<String>,
    pub eligible_rewards: Vec<TvRewardV1>,
    pub quarantined_rewards: Vec<TvRewardV1>,
}

/// Enforce GRPO whole-group isolation: any `rollout_group_id` containing even one invalid,
/// RL-ineligible, or `total: None` reward moves the entire group into quarantine.
#[must_use]
pub fn filter_grpo_eligible_groups(rewards: &[TvRewardV1]) -> GrpoGroupFilterReport {
    let mut poisoned_groups = BTreeSet::new();

    for reward in rewards {
        let group_id = reward.rollout_group_id.trim();
        let reward_invalid = group_id.is_empty()
            || !reward.evidence_valid
            || !reward.eligible_rl
            || !reward.total.is_some_and(f64::is_finite);
        if reward_invalid {
            poisoned_groups.insert(reward.rollout_group_id.clone());
        }
    }

    let mut eligible_group_set = BTreeSet::new();
    let mut quarantined_group_set = BTreeSet::new();
    let mut eligible_rewards = Vec::new();
    let mut quarantined_rewards = Vec::new();

    for reward in rewards {
        if poisoned_groups.contains(&reward.rollout_group_id) {
            quarantined_group_set.insert(reward.rollout_group_id.clone());
            quarantined_rewards.push(reward.clone());
        } else {
            eligible_group_set.insert(reward.rollout_group_id.clone());
            eligible_rewards.push(reward.clone());
        }
    }

    GrpoGroupFilterReport {
        eligible_group_ids: eligible_group_set.into_iter().collect(),
        quarantined_group_ids: quarantined_group_set.into_iter().collect(),
        eligible_rewards,
        quarantined_rewards,
    }
}

/// Strict v2.1 split taxonomy (`train`, `validation`, `sealed_test`).
///
/// Ambiguous/legacy names (`dev`, `val`, `test`, `blind`, `eval`, `holdout`) fail deserialization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TvSplitKind {
    Train,
    Validation,
    SealedTest,
}

impl TvSplitKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Train => "train",
            Self::Validation => "validation",
            Self::SealedTest => "sealed_test",
        }
    }
}

/// Tensvode `tv-split-registry-v1` entry binding a task/group/digest to a single immutable split.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvSplitRegistryEntryV1 {
    pub schema_version: String,
    pub split_group_id: String,
    pub source_id: String,
    pub repo_commit: String,
    pub root_task: String,
    pub normalized_digest: String,
    pub split: TvSplitKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_from_patch: Option<String>,
}

/// Validate every `tv-split-registry-v1` entry and enforce zero cross-split overlap across
/// `root_task`, `split_group_id`, and `normalized_digest`.
pub fn validate_split_registry_entries(entries: &[TvSplitRegistryEntryV1]) -> Result<()> {
    let mut root_task_splits: BTreeMap<String, TvSplitKind> = BTreeMap::new();
    let mut group_splits: BTreeMap<String, TvSplitKind> = BTreeMap::new();
    let mut digest_splits: BTreeMap<String, TvSplitKind> = BTreeMap::new();

    for (idx, entry) in entries.iter().enumerate() {
        let row = idx + 1;
        if entry.schema_version != SCHEMA_SPLIT_REGISTRY_V1 {
            bail!(
                "split registry entry #{row}: invalid schema_version `{}` (expected `{SCHEMA_SPLIT_REGISTRY_V1}`)",
                entry.schema_version
            );
        }
        require_non_empty(
            &format!("split registry entry #{row} split_group_id"),
            &entry.split_group_id,
        )?;
        require_non_empty(&format!("split registry entry #{row} source_id"), &entry.source_id)?;
        require_non_empty(&format!("split registry entry #{row} root_task"), &entry.root_task)?;
        require_lower_hex(
            &format!("split registry entry #{row} repo_commit"),
            &entry.repo_commit,
            40,
        )?;
        require_lower_hex(
            &format!("split registry entry #{row} normalized_digest"),
            &entry.normalized_digest,
            64,
        )?;

        let root_task_key = entry.root_task.trim().to_ascii_lowercase();
        if let Some(&existing_split) = root_task_splits.get(&root_task_key) {
            if existing_split != entry.split {
                bail!(
                    "cross-split root_task overlap on entry #{row} (`{}` in both `{}` and `{}`)",
                    entry.root_task,
                    existing_split.as_str(),
                    entry.split.as_str()
                );
            }
        } else {
            root_task_splits.insert(root_task_key, entry.split);
        }

        let group_key = entry.split_group_id.trim().to_ascii_lowercase();
        if let Some(&existing_split) = group_splits.get(&group_key) {
            if existing_split != entry.split {
                bail!(
                    "cross-split split_group_id overlap on entry #{row} (`{}` in both `{}` and `{}`)",
                    entry.split_group_id,
                    existing_split.as_str(),
                    entry.split.as_str()
                );
            }
        } else {
            group_splits.insert(group_key, entry.split);
        }

        if let Some(&existing_split) = digest_splits.get(&entry.normalized_digest) {
            if existing_split != entry.split {
                bail!(
                    "cross-split normalized_digest overlap on entry #{row} (`{}` in both `{}` and `{}`)",
                    entry.normalized_digest,
                    existing_split.as_str(),
                    entry.split.as_str()
                );
            }
        } else {
            digest_splits.insert(entry.normalized_digest.clone(), entry.split);
        }
    }

    Ok(())
}

/// Strictly parse and validate a `tv-evidence-v1` JSON object, rejecting duplicate keys,
/// unknown fields, missing `snapshot_id`, invalid schema versions, and malformed digests (B03).
pub fn parse_tv_evidence_v1_strict(raw_json: &str) -> Result<TvEvidenceV1> {
    verify_no_duplicate_json_keys(raw_json)?;
    let evidence: TvEvidenceV1 =
        serde_json::from_str(raw_json).context("failed strict tv-evidence-v1 deserialization")?;
    validate_tv_evidence_v1(&evidence)?;
    Ok(evidence)
}

/// Enforce full-coverage split registry admission (B07): reject any unregistered `root_task`,
/// `split_group_id`, or `normalized_digest`, as well as any split mismatch.
pub fn verify_split_registry_coverage(
    entries: &[TvSplitRegistryEntryV1],
    root_task: &str,
    split_group_id: &str,
    expected_split: TvSplitKind,
) -> Result<()> {
    validate_split_registry_entries(entries)?;
    let norm_root = root_task.trim().to_ascii_lowercase();
    let norm_group = split_group_id.trim().to_ascii_lowercase();
    let norm_digest = normalized_task_digest(root_task);
    let mut matched = false;
    for entry in entries {
        let same_root = entry.root_task.trim().to_ascii_lowercase() == norm_root;
        let same_group = entry.split_group_id.trim().to_ascii_lowercase() == norm_group;
        let same_digest = entry.normalized_digest == norm_digest;
        if (same_root || same_group || same_digest) && entry.split != expected_split {
            bail!(
                "split registry conflict: task `{root_task}` / group `{split_group_id}` registered as `{}` instead of `{}`",
                entry.split.as_str(),
                expected_split.as_str()
            );
        }
        if same_root && same_group && same_digest && entry.split == expected_split {
            matched = true;
        }
    }
    if !matched {
        bail!("unregistered task `{root_task}` / group `{split_group_id}` rejected by full-coverage split registry");
    }
    Ok(())
}

/// Reject any JSON line containing duplicate keys in any object at any nesting depth.
pub fn verify_no_duplicate_json_keys(line: &str) -> Result<()> {
    let mut deserializer = serde_json::Deserializer::from_str(line);
    NoDupKeysSeed { depth: 0 }
        .deserialize(&mut deserializer)
        .map_err(|err| anyhow::anyhow!("JSON duplicate-key/syntax check failed: {err}"))?;
    deserializer
        .end()
        .map_err(|err| anyhow::anyhow!("trailing characters after JSON value: {err}"))?;
    Ok(())
}

/// Serialize `rows` as canonical UTF-8 JSONL, verifying zero duplicate JSON keys and zero raw
/// secrets before atomically writing with `0600` permissions (Unix). Returns the 64-character
/// lowercase SHA-256 hex digest of the persisted bytes.
pub fn write_canonical_jsonl_atomic<T: Serialize>(path: &Path, rows: &[T]) -> Result<String> {
    let mut bytes = Vec::new();
    for (idx, row) in rows.iter().enumerate() {
        let line = serde_json::to_string(row)
            .with_context(|| format!("failed serializing canonical JSONL row {}", idx + 1))?;
        if line.contains('\n') || line.contains('\r') {
            bail!("canonical JSONL row {} contains raw newline", idx + 1);
        }
        verify_no_duplicate_json_keys(&line)
            .with_context(|| format!("canonical JSONL row {} contains duplicate JSON keys", idx + 1))?;
        if redact_secrets(&line) != line {
            bail!(
                "unredacted secret detected while writing canonical JSONL row {}",
                idx + 1
            );
        }
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
    }

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_private_dir(parent)?;
    }

    write_private_atomic_exact(path, &bytes)?;
    Ok(sha256_hex_lower(&bytes))
}

/// Strictly parse a UTF-8 JSONL file, rejecting duplicate keys in every non-empty line before
/// deserializing into `T`.
pub fn parse_strict_jsonl_file<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    let raw_bytes = fs::read(path).with_context(|| format!("failed reading strict JSONL file {}", path.display()))?;
    let raw_text = String::from_utf8(raw_bytes)
        .with_context(|| format!("strict JSONL file {} is not valid UTF-8", path.display()))?;

    let mut rows = Vec::new();
    for (idx, raw_line) in raw_text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        verify_no_duplicate_json_keys(trimmed)
            .with_context(|| format!("duplicate JSON key or malformed syntax on line {}", idx + 1))?;
        let parsed: T =
            serde_json::from_str(trimmed).with_context(|| format!("failed deserializing JSONL line {}", idx + 1))?;
        rows.push(parsed);
    }

    Ok(rows)
}

/// External execution context supplied alongside an [`S8SandboxLoopReport`] when building
/// `tv-evidence-v1` and `tv-reward-v1` records.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct S8EvidenceContext {
    pub run_id: String,
    pub producer_version: String,
    pub evidence_id: String,
    pub rollout_id: String,
    pub root_task: String,
    pub rollout_group_id: String,
    pub snapshot_id: String,
    pub runner_id: String,
    pub image_digest: String,
    pub suite_digest: String,
    pub log_digest: String,
    pub expected_tests: u32,
    pub wall_ms: f64,
    pub peak_rss_mib: f64,
    #[serde(default)]
    pub resource_events: Vec<TvResourceEvent>,
    #[serde(default)]
    pub suite_tampered: bool,
    #[serde(default)]
    pub infra_failure: bool,
    #[serde(default)]
    pub allow_attributed_timeout_zero: bool,
}

/// Pure read-only adapter mapping an [`S8SandboxLoopReport`] plus [`S8EvidenceContext`] into a
/// validated [`TvEvidenceV1`] and deterministic [`TvRewardV1`].
pub fn build_tv_evidence_from_s8(
    report: &S8SandboxLoopReport,
    ctx: &S8EvidenceContext,
) -> Result<(TvEvidenceV1, TvRewardV1)> {
    let ev = report.verification_evidence.as_ref();
    let last_round = report.rounds.last();

    let repo_commit = ev.map(|item| item.parent_commit.trim().to_owned()).unwrap_or_default();

    let patch_digest = ev
        .map(|item| item.patch_sha256.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| last_round.map(|r| r.diff_sha256.trim()))
        .unwrap_or_default()
        .to_owned();

    let suite_tampered = ctx.suite_tampered
        || ev.is_some_and(|item| {
            item.promotion_block_reasons
                .iter()
                .any(|reason| reason == "suite_digest_mismatch")
        });
    let suite_intact = !suite_tampered;
    let repo_clean = report.live_repo_untouched && ev.is_none_or(|item| item.original_repo_clean);

    let tests_ran = derive_s8_tests_ran(report, ctx.expected_tests);
    let timed_out = ev.is_some_and(|item| item.per_case_diff.iter().any(|c| c.candidate_timed_out))
        || last_round.is_some_and(|r| r.failure_case_results.iter().any(|c| c.timed_out));

    let passed = ev.map_or_else(
        || last_round.is_some_and(|r| r.applied_cleanly && r.verify_passed),
        |item| item.full_regression_passed && last_round.is_none_or(|r| r.applied_cleanly && r.verify_passed),
    );

    let apply_failed = last_round.is_some_and(|r| !r.applied_cleanly);

    let exit_code = if apply_failed {
        last_round
            .and_then(|r| r.verify_exit_code)
            .filter(|&code| code != 0)
            .unwrap_or(1)
    } else if let Some(code) = last_round.and_then(|r| r.verify_exit_code) {
        code
    } else if let Some(code) = ev.and_then(|item| {
        item.per_case_diff
            .iter()
            .find_map(|case| (!case.candidate_passed).then_some(case.candidate_exit_code).flatten())
    }) {
        code
    } else if timed_out {
        124
    } else if passed {
        0
    } else {
        1
    };

    let signal = if exit_code == 137 {
        Some(9)
    } else if exit_code > 128 && exit_code <= 192 {
        Some(exit_code - 128)
    } else {
        None
    };

    let has_attributed_oom = ctx.resource_events.iter().any(is_attributed_oom_event);
    let outcome = if suite_tampered {
        TvEvidenceOutcome::TestSuiteTampered
    } else if ctx.infra_failure {
        TvEvidenceOutcome::InfraOrRunnerFailure
    } else if (exit_code == 137 || signal == Some(9)) && !has_attributed_oom {
        TvEvidenceOutcome::UnattributedExit137
    } else if timed_out {
        TvEvidenceOutcome::AttributedModelTimeout
    } else if apply_failed {
        TvEvidenceOutcome::CredibleCompileFailed
    } else if passed {
        if ctx.expected_tests == 0 || tests_ran < ctx.expected_tests {
            TvEvidenceOutcome::EmptySuiteClaimedPass
        } else {
            TvEvidenceOutcome::AllRequiredPassed
        }
    } else if tests_ran > 0 {
        TvEvidenceOutcome::AssertionFailed
    } else {
        TvEvidenceOutcome::CredibleCompileFailed
    };

    let evidence = TvEvidenceV1 {
        schema_version: SCHEMA_EVIDENCE_V1.to_owned(),
        run_id: ctx.run_id.clone(),
        created_at_utc: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        producer_version: ctx.producer_version.clone(),
        evidence_id: ctx.evidence_id.clone(),
        rollout_id: ctx.rollout_id.clone(),
        root_task: ctx.root_task.clone(),
        rollout_group_id: ctx.rollout_group_id.clone(),
        snapshot_id: ctx.snapshot_id.clone(),
        patch_digest,
        repo_commit,
        runner_id: ctx.runner_id.clone(),
        image_digest: ctx.image_digest.clone(),
        suite_digest: ctx.suite_digest.clone(),
        expected_tests: ctx.expected_tests,
        tests_ran,
        exit: TvEvidenceExit {
            code: exit_code,
            timed_out,
            signal,
        },
        metrics: TvEvidenceMetrics {
            wall_ms: ctx.wall_ms,
            peak_rss_mib: ctx.peak_rss_mib,
        },
        resource_events: ctx.resource_events.clone(),
        log_digest: ctx.log_digest.clone(),
        attestation: TvEvidenceAttestation {
            outcome,
            suite_intact,
            repo_clean,
        },
    };

    validate_tv_evidence_v1(&evidence)?;
    let reward = evaluate_reward_truth_v2_1(&evidence, ctx.allow_attributed_timeout_zero);
    Ok((evidence, reward))
}

fn derive_s8_tests_ran(report: &S8SandboxLoopReport, expected_tests: u32) -> u32 {
    if let Some(ev) = report.verification_evidence.as_ref()
        && !ev.per_case_diff.is_empty()
    {
        return u32::try_from(ev.per_case_diff.len()).unwrap_or(u32::MAX);
    }

    if let Some(last_round) = report.rounds.last() {
        if !last_round.failure_case_results.is_empty() {
            return u32::try_from(last_round.failure_case_results.len()).unwrap_or(u32::MAX);
        }
        if report.verification_mode == S8VerificationMode::FastCheck
            && last_round.applied_cleanly
            && last_round.verify_exit_code.is_some()
        {
            return expected_tests;
        }
    }

    0
}

fn build_reward(
    evidence: &TvEvidenceV1,
    evidence_valid: bool,
    total: Option<f64>,
    eligible_rft: bool,
    eligible_rl: bool,
    reason: &str,
) -> TvRewardV1 {
    TvRewardV1 {
        schema_version: SCHEMA_REWARD_V1.to_owned(),
        evidence_id: evidence.evidence_id.clone(),
        root_task: evidence.root_task.clone(),
        rollout_group_id: evidence.rollout_group_id.clone(),
        snapshot_id: evidence.snapshot_id.clone(),
        patch_digest: evidence.patch_digest.clone(),
        rule_version: RULE_VERSION_REWARD_TRUTH_V2_1.to_owned(),
        evidence_valid,
        total,
        eligible_rft,
        eligible_rl,
        reason: reason.to_owned(),
    }
}

fn quarantined_reward(evidence: &TvEvidenceV1, reason: &str) -> TvRewardV1 {
    build_reward(evidence, false, None, false, false, reason)
}

fn require_non_empty(field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        bail!("field `{field}` must not be empty");
    }
    Ok(())
}

fn validate_utc_rfc3339(field: &str, value: &str) -> Result<()> {
    if value.trim() != value || value.is_empty() {
        bail!("field `{field}` must be a trimmed RFC-3339 UTC timestamp");
    }
    if !(value.ends_with('Z') || value.ends_with("+00:00")) {
        bail!("field `{field}` must be UTC (ending in `Z` or `+00:00`), got `{value}`");
    }
    DateTime::parse_from_rfc3339(value).with_context(|| format!("field `{field}` is not valid RFC-3339: `{value}`"))?;
    Ok(())
}

pub(crate) fn is_lower_hex(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn require_lower_hex(field: &str, value: &str, expected_len: usize) -> Result<()> {
    if !is_lower_hex(value, expected_len) {
        bail!("field `{field}` must be exact {expected_len}-char lowercase hex, got `{value}`");
    }
    Ok(())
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
        .with_context(|| format!("failed creating temp canonical JSONL file {}", tmp_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("failed setting 0600 on {}", tmp_path.display()))?;
    }
    file.write_all(bytes)
        .with_context(|| format!("failed writing temp canonical JSONL file {}", tmp_path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed syncing temp canonical JSONL file {}", tmp_path.display()))?;
    fs::rename(&tmp_path, path).with_context(|| {
        format!(
            "failed atomically replacing {} with {}",
            path.display(),
            tmp_path.display()
        )
    })
}

/// Serde `DeserializeSeed` recursively validating zero duplicate keys in every JSON object.
struct NoDupKeysSeed {
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for NoDupKeysSeed {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        if self.depth > MAX_JSON_NESTING_DEPTH {
            return Err(de::Error::custom(format!(
                "JSON nesting depth exceeded maximum {MAX_JSON_NESTING_DEPTH}"
            )));
        }
        deserializer.deserialize_any(NoDupKeysVisitor { depth: self.depth })
    }
}

struct NoDupKeysVisitor {
    depth: usize,
}

impl<'de> Visitor<'de> for NoDupKeysVisitor {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any valid JSON value without duplicate object keys")
    }

    fn visit_bool<E>(self, _v: bool) -> std::result::Result<Self::Value, E> {
        Ok(())
    }

    fn visit_i64<E>(self, _v: i64) -> std::result::Result<Self::Value, E> {
        Ok(())
    }

    fn visit_u64<E>(self, _v: u64) -> std::result::Result<Self::Value, E> {
        Ok(())
    }

    fn visit_f64<E>(self, _v: f64) -> std::result::Result<Self::Value, E> {
        Ok(())
    }

    fn visit_str<E>(self, _v: &str) -> std::result::Result<Self::Value, E> {
        Ok(())
    }

    fn visit_string<E>(self, _v: String) -> std::result::Result<Self::Value, E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
        Ok(())
    }

    fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        while seq
            .next_element_seed(NoDupKeysSeed { depth: self.depth + 1 })?
            .is_some()
        {}
        Ok(())
    }

    fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut seen = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom(format!("duplicate JSON object key `{key}`")));
            }
            map.next_value_seed(NoDupKeysSeed { depth: self.depth + 1 })?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::self_system::evolution::s8_sandbox_loop::{
        CaseComparisonEntry, ProposalVerificationEvidence, ProposalVerificationTier, S8RoundOutcome,
    };

    const HEX_64_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HEX_64_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const HEX_64_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const HEX_64_D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const HEX_40_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    fn sample_valid_evidence() -> TvEvidenceV1 {
        TvEvidenceV1 {
            schema_version: SCHEMA_EVIDENCE_V1.to_owned(),
            run_id: "run-001".to_owned(),
            created_at_utc: "2026-12-14T12:00:00Z".to_owned(),
            producer_version: "prx-0.9.28".to_owned(),
            evidence_id: "ev-001".to_owned(),
            rollout_id: "ro-001".to_owned(),
            root_task: "Fix null deref in parser".to_owned(),
            rollout_group_id: "grp-001".to_owned(),
            snapshot_id: "snap-001".to_owned(),
            patch_digest: HEX_64_A.to_owned(),
            repo_commit: HEX_40_COMMIT.to_owned(),
            runner_id: "runner-mac-1".to_owned(),
            image_digest: HEX_64_B.to_owned(),
            suite_digest: HEX_64_C.to_owned(),
            expected_tests: 4,
            tests_ran: 4,
            exit: TvEvidenceExit {
                code: 0,
                timed_out: false,
                signal: None,
            },
            metrics: TvEvidenceMetrics {
                wall_ms: 1234.5,
                peak_rss_mib: 256.25,
            },
            resource_events: Vec::new(),
            log_digest: HEX_64_D.to_owned(),
            attestation: TvEvidenceAttestation {
                outcome: TvEvidenceOutcome::AllRequiredPassed,
                suite_intact: true,
                repo_clean: true,
            },
        }
    }

    fn sample_s8_context() -> S8EvidenceContext {
        S8EvidenceContext {
            run_id: "s8-run-001".to_owned(),
            producer_version: "prx-0.9.28".to_owned(),
            evidence_id: "ev-s8-001".to_owned(),
            rollout_id: "ro-s8-001".to_owned(),
            root_task: "Fix null deref in parser".to_owned(),
            rollout_group_id: "grp-s8-001".to_owned(),
            snapshot_id: "snap-s8-001".to_owned(),
            runner_id: "prx-s8-local".to_owned(),
            image_digest: HEX_64_B.to_owned(),
            suite_digest: HEX_64_C.to_owned(),
            log_digest: HEX_64_D.to_owned(),
            expected_tests: 2,
            wall_ms: 420.0,
            peak_rss_mib: 128.0,
            resource_events: Vec::new(),
            suite_tampered: false,
            infra_failure: false,
            allow_attributed_timeout_zero: false,
        }
    }

    #[test]
    fn exact_abec9d6_schema_constants_and_normalized_task_digest_vector() {
        assert_eq!(SCHEMA_SPLIT_REGISTRY_V1, "tv-split-registry-v1");
        assert_eq!(SCHEMA_SNAPSHOT_V1, "tv-snapshot-v1");
        assert_eq!(SCHEMA_ROLLOUT_V1, "tv-rollout-v1");
        assert_eq!(SCHEMA_EVIDENCE_V1, "tv-evidence-v1");
        assert_eq!(SCHEMA_REWARD_V1, "tv-reward-v1");
        assert_eq!(SCHEMA_PAIR_V1, "tv-pair-v1");
        assert_eq!(SCHEMA_STEP_LABEL_V1, "tv-step-label-v1");
        assert_eq!(SCHEMA_RUN_V1, "tv-run-v1");
        assert_eq!(SCHEMA_STEP_RECEIPT_V1, "tv-step-receipt-v1");
        assert_eq!(RULE_VERSION_REWARD_TRUTH_V2_1, "tv-reward-truth-v2.1");

        assert_eq!(
            normalized_task_digest("Fix  null   deref\nin parser"),
            "1c291821e00255f93b7f6cec681839abb427d5b7d7b5f118f4a34d8857b2ea51"
        );
        // Leading/trailing whitespace, tabs, CRLF, and case variations must collapse identically.
        assert_eq!(
            normalized_task_digest("  \t FIX\r\nNULL\tDEREF   IN   PARSER \n "),
            "1c291821e00255f93b7f6cec681839abb427d5b7d7b5f118f4a34d8857b2ea51"
        );
    }

    #[test]
    fn tv_evidence_v1_validation_accepts_valid_and_rejects_malformed_fields() {
        let valid = sample_valid_evidence();
        assert!(validate_tv_evidence_v1(&valid).is_ok());

        let mut plus_zero = valid.clone();
        plus_zero.created_at_utc = "2026-12-14T12:00:00+00:00".to_owned();
        assert!(validate_tv_evidence_v1(&plus_zero).is_ok());

        // Non-UTC timezone offset must fail.
        let mut non_utc = valid.clone();
        non_utc.created_at_utc = "2026-12-14T16:00:00+04:00".to_owned();
        assert!(validate_tv_evidence_v1(&non_utc).is_err());

        // Uppercase hex digest must fail.
        let mut upper_hex = valid.clone();
        upper_hex.patch_digest = HEX_64_A.to_ascii_uppercase();
        assert!(validate_tv_evidence_v1(&upper_hex).is_err());

        // Short repo_commit must fail.
        let mut bad_commit = valid.clone();
        bad_commit.repo_commit = "0123456789abcdef".to_owned();
        assert!(validate_tv_evidence_v1(&bad_commit).is_err());

        // Negative or non-finite metrics must fail.
        let mut neg_wall = valid.clone();
        neg_wall.metrics.wall_ms = -1.0;
        assert!(validate_tv_evidence_v1(&neg_wall).is_err());

        let mut nan_rss = valid.clone();
        nan_rss.metrics.peak_rss_mib = f64::NAN;
        assert!(validate_tv_evidence_v1(&nan_rss).is_err());

        // Wire JSON field names must match Tensvode spec exactly.
        let json_val = serde_json::to_value(&valid).expect("serialize tv-evidence-v1");
        let obj = json_val.as_object().expect("json object");
        for field in [
            "schema_version",
            "run_id",
            "created_at_utc",
            "producer_version",
            "evidence_id",
            "rollout_id",
            "root_task",
            "rollout_group_id",
            "snapshot_id",
            "patch_digest",
            "repo_commit",
            "runner_id",
            "image_digest",
            "suite_digest",
            "expected_tests",
            "tests_ran",
            "exit",
            "metrics",
            "resource_events",
            "log_digest",
            "attestation",
        ] {
            assert!(obj.contains_key(field), "missing required JSON key `{field}`");
        }
        assert_eq!(obj["attestation"]["outcome"], "AllRequiredPassed");
    }

    #[test]
    fn reward_truth_table_v2_1_covers_every_outcome_and_fail_closed_guard() {
        // 1. AllRequiredPassed -> 1.0, RFT + RL eligible.
        let valid = sample_valid_evidence();
        let r_pass = evaluate_reward_truth_v2_1(&valid, false);
        assert_eq!(r_pass.schema_version, SCHEMA_REWARD_V1);
        assert_eq!(r_pass.rule_version, RULE_VERSION_REWARD_TRUTH_V2_1);
        assert!(r_pass.evidence_valid);
        assert_eq!(r_pass.total, Some(1.0));
        assert!(r_pass.eligible_rft);
        assert!(r_pass.eligible_rl);
        assert_eq!(r_pass.reason, "verified_all_required_passed");

        // AllRequiredPassed with fewer tests_ran than expected_tests -> quarantined.
        let mut partial_pass = valid.clone();
        partial_pass.tests_ran = 3;
        let r_partial = evaluate_reward_truth_v2_1(&partial_pass, false);
        assert!(!r_partial.evidence_valid);
        assert_eq!(r_partial.total, None);
        assert_eq!(r_partial.reason, "quarantined_incomplete_or_empty_pass_claim");

        // 2. Invalid schema -> quarantined before outcome switch.
        let mut invalid_schema = valid.clone();
        invalid_schema.run_id = "   ".to_owned();
        let r_bad_schema = evaluate_reward_truth_v2_1(&invalid_schema, false);
        assert!(!r_bad_schema.evidence_valid);
        assert_eq!(r_bad_schema.total, None);
        assert_eq!(r_bad_schema.reason, "quarantined_invalid_evidence_schema");

        // 3. Untrusted environment (suite_intact=false or repo_clean=false).
        let mut dirty_repo = valid.clone();
        dirty_repo.attestation.repo_clean = false;
        let r_dirty = evaluate_reward_truth_v2_1(&dirty_repo, false);
        assert!(!r_dirty.evidence_valid);
        assert_eq!(r_dirty.reason, "quarantined_untrusted_environment");

        // 4. Exit 137 / SIGKILL without attributed OOM -> quarantined.
        let mut exit_137 = valid.clone();
        exit_137.exit.code = 137;
        exit_137.exit.signal = Some(9);
        exit_137.attestation.outcome = TvEvidenceOutcome::AssertionFailed;
        let r_137 = evaluate_reward_truth_v2_1(&exit_137, false);
        assert!(!r_137.evidence_valid);
        assert_eq!(r_137.total, None);
        assert_eq!(r_137.reason, "quarantined_exit_137_unattributed_oom");

        // Exit 137 WITH attributed cgroup OOM event -> passes OOM guard into outcome switch.
        let mut exit_137_oom = exit_137;
        exit_137_oom.resource_events.push(TvResourceEvent {
            kind: "cgroup_oom".to_owned(),
            source: "cgroup.events".to_owned(),
            detail: "oom_kill 1".to_owned(),
            timestamp_utc: Some("2026-12-14T12:00:01Z".to_owned()),
        });
        assert!(is_attributed_oom_event(&exit_137_oom.resource_events[0]));
        let r_137_oom = evaluate_reward_truth_v2_1(&exit_137_oom, false);
        assert!(r_137_oom.evidence_valid);
        assert_eq!(r_137_oom.total, Some(0.0));
        assert!(!r_137_oom.eligible_rft);
        assert!(r_137_oom.eligible_rl);
        assert_eq!(r_137_oom.reason, "verified_assertion_failed");

        // 5. AssertionFailed with 0 tests_ran -> quarantined.
        let mut zero_assert = valid.clone();
        zero_assert.tests_ran = 0;
        zero_assert.attestation.outcome = TvEvidenceOutcome::AssertionFailed;
        let r_zero_assert = evaluate_reward_truth_v2_1(&zero_assert, false);
        assert!(!r_zero_assert.evidence_valid);
        assert_eq!(r_zero_assert.reason, "quarantined_zero_tests_assertion_claim");

        // 6. CredibleCompileFailed: exit != 0 -> 0.0 RL-only; exit == 0 -> quarantined.
        let mut compile_fail = valid.clone();
        compile_fail.exit.code = 101;
        compile_fail.tests_ran = 0;
        compile_fail.attestation.outcome = TvEvidenceOutcome::CredibleCompileFailed;
        let r_compile = evaluate_reward_truth_v2_1(&compile_fail, false);
        assert!(r_compile.evidence_valid);
        assert_eq!(r_compile.total, Some(0.0));
        assert!(!r_compile.eligible_rft);
        assert!(r_compile.eligible_rl);
        assert_eq!(r_compile.reason, "verified_credible_compile_failed");

        compile_fail.exit.code = 0;
        let r_compile_zero = evaluate_reward_truth_v2_1(&compile_fail, false);
        assert!(!r_compile_zero.evidence_valid);
        assert_eq!(r_compile_zero.reason, "quarantined_zero_exit_compile_failure");

        // 7. Quarantine-only outcomes.
        for (outcome, expected_reason) in [
            (TvEvidenceOutcome::TestSuiteTampered, "quarantined_test_suite_tampered"),
            (
                TvEvidenceOutcome::EmptySuiteClaimedPass,
                "quarantined_empty_suite_claimed_pass",
            ),
            (
                TvEvidenceOutcome::InfraOrRunnerFailure,
                "quarantined_infra_or_runner_failure",
            ),
            (
                TvEvidenceOutcome::UnattributedExit137,
                "quarantined_exit_137_unattributed_oom",
            ),
        ] {
            let mut ev = valid.clone();
            ev.attestation.outcome = outcome;
            let rew = evaluate_reward_truth_v2_1(&ev, false);
            assert!(!rew.evidence_valid);
            assert_eq!(rew.total, None);
            assert!(!rew.eligible_rft);
            assert!(!rew.eligible_rl);
            assert_eq!(rew.reason, expected_reason);
        }

        // 8. AttributedModelTimeout depends on allow_attributed_timeout_zero + non-empty resource_events.
        let mut timeout_ev = valid;
        timeout_ev.exit.code = 124;
        timeout_ev.exit.timed_out = true;
        timeout_ev.attestation.outcome = TvEvidenceOutcome::AttributedModelTimeout;
        timeout_ev.resource_events.push(TvResourceEvent {
            kind: "wall_timeout".to_owned(),
            source: "sandbox_runner".to_owned(),
            detail: "exceeded 300s".to_owned(),
            timestamp_utc: None,
        });
        let r_timeout_disallowed = evaluate_reward_truth_v2_1(&timeout_ev, false);
        assert!(!r_timeout_disallowed.evidence_valid);
        assert_eq!(
            r_timeout_disallowed.reason,
            "quarantined_unattributed_or_disallowed_timeout"
        );

        let r_timeout_allowed = evaluate_reward_truth_v2_1(&timeout_ev, true);
        assert!(r_timeout_allowed.evidence_valid);
        assert_eq!(r_timeout_allowed.total, Some(0.0));
        assert!(!r_timeout_allowed.eligible_rft);
        assert!(r_timeout_allowed.eligible_rl);
        assert_eq!(r_timeout_allowed.reason, "verified_attributed_model_timeout");
    }

    #[test]
    fn grpo_group_filter_quarantines_entire_rollout_group_on_single_poisoned_reward() {
        let mut ev_clean_1 = sample_valid_evidence();
        ev_clean_1.evidence_id = "ev-clean-1".to_owned();
        ev_clean_1.rollout_group_id = "grp-clean".to_owned();

        let mut ev_clean_2 = sample_valid_evidence();
        ev_clean_2.evidence_id = "ev-clean-2".to_owned();
        ev_clean_2.rollout_group_id = "grp-clean".to_owned();
        ev_clean_2.attestation.outcome = TvEvidenceOutcome::AssertionFailed;

        let mut ev_mixed_good = sample_valid_evidence();
        ev_mixed_good.evidence_id = "ev-mixed-good".to_owned();
        ev_mixed_good.rollout_group_id = "grp-poisoned".to_owned();

        let mut ev_mixed_bad = sample_valid_evidence();
        ev_mixed_bad.evidence_id = "ev-mixed-bad".to_owned();
        ev_mixed_bad.rollout_group_id = "grp-poisoned".to_owned();
        ev_mixed_bad.attestation.outcome = TvEvidenceOutcome::InfraOrRunnerFailure;

        let rewards = vec![
            evaluate_reward_truth_v2_1(&ev_clean_1, false),
            evaluate_reward_truth_v2_1(&ev_mixed_good, false),
            evaluate_reward_truth_v2_1(&ev_clean_2, false),
            evaluate_reward_truth_v2_1(&ev_mixed_bad, false),
        ];

        let filtered = filter_grpo_eligible_groups(&rewards);
        assert_eq!(filtered.eligible_group_ids, vec!["grp-clean".to_owned()]);
        assert_eq!(filtered.quarantined_group_ids, vec!["grp-poisoned".to_owned()]);
        assert_eq!(filtered.eligible_rewards.len(), 2);
        assert_eq!(filtered.quarantined_rewards.len(), 2);
        assert!(
            filtered
                .quarantined_rewards
                .iter()
                .any(|r| r.evidence_id == "ev-mixed-good")
        );
    }

    #[test]
    fn split_registry_rejects_ambiguous_splits_and_cross_split_overlap() {
        for bad_split in ["dev", "val", "test", "blind", "eval", "holdout"] {
            let raw = format!("\"{bad_split}\"");
            assert!(
                serde_json::from_str::<TvSplitKind>(&raw).is_err(),
                "TvSplitKind must reject `{bad_split}`"
            );
        }
        assert_eq!(
            serde_json::from_str::<TvSplitKind>("\"train\"").expect("train"),
            TvSplitKind::Train
        );
        assert_eq!(
            serde_json::from_str::<TvSplitKind>("\"validation\"").expect("validation"),
            TvSplitKind::Validation
        );
        assert_eq!(
            serde_json::from_str::<TvSplitKind>("\"sealed_test\"").expect("sealed_test"),
            TvSplitKind::SealedTest
        );

        let train_entry = TvSplitRegistryEntryV1 {
            schema_version: SCHEMA_SPLIT_REGISTRY_V1.to_owned(),
            split_group_id: "grp-a".to_owned(),
            source_id: "src-1".to_owned(),
            repo_commit: HEX_40_COMMIT.to_owned(),
            root_task: "Fix null deref in parser".to_owned(),
            normalized_digest: normalized_task_digest("Fix null deref in parser"),
            split: TvSplitKind::Train,
            derived_from_patch: None,
        };
        let val_entry = TvSplitRegistryEntryV1 {
            schema_version: SCHEMA_SPLIT_REGISTRY_V1.to_owned(),
            split_group_id: "grp-b".to_owned(),
            source_id: "src-2".to_owned(),
            repo_commit: HEX_40_COMMIT.to_owned(),
            root_task: "Handle empty HTTP response body".to_owned(),
            normalized_digest: normalized_task_digest("Handle empty HTTP response body"),
            split: TvSplitKind::Validation,
            derived_from_patch: Some(HEX_64_A.to_owned()),
        };
        assert!(validate_split_registry_entries(&[train_entry.clone(), val_entry.clone()]).is_ok());

        // Overlap by root_task (case-insensitive).
        let mut overlap_task = val_entry.clone();
        overlap_task.root_task = "FIX NULL DEREF IN PARSER".to_owned();
        overlap_task.split = TvSplitKind::SealedTest;
        assert!(validate_split_registry_entries(&[train_entry.clone(), overlap_task]).is_err());

        // Overlap by split_group_id (case-insensitive).
        let mut overlap_group = val_entry.clone();
        overlap_group.split_group_id = "GRP-A".to_owned();
        assert!(validate_split_registry_entries(&[train_entry.clone(), overlap_group]).is_err());

        // Overlap by normalized_digest even with distinct root_task text.
        let mut overlap_digest = val_entry;
        overlap_digest.root_task = "Fix  null   deref\nin parser".to_owned();
        overlap_digest.normalized_digest = normalized_task_digest(&overlap_digest.root_task);
        assert!(validate_split_registry_entries(&[train_entry, overlap_digest]).is_err());
    }

    #[test]
    fn strict_jsonl_rejects_duplicate_keys_and_writes_0600_canonically() {
        assert!(verify_no_duplicate_json_keys(r#"{"a":1,"b":{"c":2,"d":[1,{"e":3}]}}"#).is_ok());
        assert!(verify_no_duplicate_json_keys(r#"{"a":1,"a":2}"#).is_err());
        assert!(verify_no_duplicate_json_keys(r#"{"outer":{"dup":1,"dup":2}}"#).is_err());
        assert!(verify_no_duplicate_json_keys(r#"{"arr":[{"k":1,"k":2}]}"#).is_err());
        assert!(verify_no_duplicate_json_keys(r#"{"a":1,"\u0061":2}"#).is_err());

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("evidence.jsonl");
        let rows = vec![sample_valid_evidence()];
        let sha = write_canonical_jsonl_atomic(&path, &rows).expect("write jsonl");
        assert_eq!(sha.len(), 64);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let parsed: Vec<TvEvidenceV1> = parse_strict_jsonl_file(&path).expect("parse jsonl");
        assert_eq!(parsed, rows);

        // Secret leak must be refused by write_canonical_jsonl_atomic.
        let mut leaky = sample_valid_evidence();
        leaky.root_task = "leaked key sk-live-syntheticsecret987654321".to_owned();
        let leaky_path = dir.path().join("leaky.jsonl");
        assert!(write_canonical_jsonl_atomic(&leaky_path, &[leaky]).is_err());

        // Duplicate-key line on disk must be rejected by parse_strict_jsonl_file.
        let dup_path = dir.path().join("dup.jsonl");
        fs::write(&dup_path, "{\"code\":0,\"code\":1,\"timed_out\":false}\n").expect("write dup");
        assert!(parse_strict_jsonl_file::<TvEvidenceExit>(&dup_path).is_err());
    }

    #[test]
    fn s8_adapter_maps_verified_pass_assertion_fail_and_unattributed_137() {
        let ctx = sample_s8_context();

        // Passing S8 SuiteVerification report with 2 cases.
        let pass_report = S8SandboxLoopReport {
            run_id: "s8-run-001".to_owned(),
            verified: true,
            rounds_used: 1,
            proposal_id: Some("prop-1".to_owned()),
            live_repo_untouched: true,
            rounds: vec![S8RoundOutcome {
                round: 1,
                applied_cleanly: true,
                verify_exit_code: Some(0),
                verify_passed: true,
                error_summary: String::new(),
                diff_sha256: HEX_64_A.to_owned(),
                failed_case_ids: Vec::new(),
                failure_case_results: Vec::new(),
                entered_full_regression: true,
                full_regression_passed: true,
                holdout_passed: true,
            }],
            negative_entries_recorded: 0,
            verification_mode: S8VerificationMode::SuiteVerification,
            verification_evidence: Some(ProposalVerificationEvidence {
                tier: ProposalVerificationTier::Promotable,
                promotable: true,
                promotion_block_reasons: Vec::new(),
                parent_commit: HEX_40_COMMIT.to_owned(),
                patch_sha256: HEX_64_A.to_owned(),
                parent_artifact_digest: HEX_64_B.to_owned(),
                candidate_artifact_digest: HEX_64_C.to_owned(),
                original_failures_reverified: true,
                full_regression_passed: true,
                holdout_passed: true,
                per_case_diff: vec![
                    CaseComparisonEntry {
                        suite_kind: "regression_suite".to_owned(),
                        case_id: "case-1".to_owned(),
                        case_digest: HEX_64_D.to_owned(),
                        parent_passed: Some(false),
                        candidate_passed: true,
                        status: "improved".to_owned(),
                        parent_exit_code: Some(1),
                        candidate_exit_code: Some(0),
                        candidate_timed_out: false,
                    },
                    CaseComparisonEntry {
                        suite_kind: "regression_suite".to_owned(),
                        case_id: "case-2".to_owned(),
                        case_digest: HEX_64_D.to_owned(),
                        parent_passed: Some(true),
                        candidate_passed: true,
                        status: "unchanged_pass".to_owned(),
                        parent_exit_code: Some(0),
                        candidate_exit_code: Some(0),
                        candidate_timed_out: false,
                    },
                ],
                original_repo_clean: true,
            }),
        };

        let (ev_pass, rew_pass) = build_tv_evidence_from_s8(&pass_report, &ctx).expect("s8 pass");
        assert_eq!(ev_pass.tests_ran, 2);
        assert_eq!(ev_pass.attestation.outcome, TvEvidenceOutcome::AllRequiredPassed);
        assert!(rew_pass.evidence_valid);
        assert_eq!(rew_pass.total, Some(1.0));
        assert!(rew_pass.eligible_rft);
        assert!(rew_pass.eligible_rl);

        // Failing assertion with 2 cases ran -> verified_assertion_failed (0.0, RL eligible).
        let mut fail_report = pass_report;
        fail_report.verified = false;
        fail_report.rounds[0].verify_exit_code = Some(1);
        fail_report.rounds[0].verify_passed = false;
        if let Some(ref mut ve) = fail_report.verification_evidence {
            ve.full_regression_passed = false;
            ve.per_case_diff[0].candidate_passed = false;
            ve.per_case_diff[0].candidate_exit_code = Some(1);
        }
        let (ev_fail, rew_fail) = build_tv_evidence_from_s8(&fail_report, &ctx).expect("s8 fail");
        assert_eq!(ev_fail.attestation.outcome, TvEvidenceOutcome::AssertionFailed);
        assert!(rew_fail.evidence_valid);
        assert_eq!(rew_fail.total, Some(0.0));
        assert!(!rew_fail.eligible_rft);
        assert!(rew_fail.eligible_rl);

        // Exit 137 without attributed OOM -> quarantined.
        let mut oom_report = fail_report;
        oom_report.rounds[0].verify_exit_code = Some(137);
        let (ev_137, rew_137) = build_tv_evidence_from_s8(&oom_report, &ctx).expect("s8 137");
        assert_eq!(ev_137.exit.signal, Some(9));
        assert_eq!(ev_137.attestation.outcome, TvEvidenceOutcome::UnattributedExit137);
        assert!(!rew_137.evidence_valid);
        assert_eq!(rew_137.total, None);
        assert_eq!(rew_137.reason, "quarantined_exit_137_unattributed_oom");
    }
}
