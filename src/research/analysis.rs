//! B2.06 / B2.08 Independent Research Review, Bidirectional Trial Reconciliation, and
//! Paired Cluster Bootstrap Statistics.
//!
//! Enforces:
//! - Independent reviewer identity (`reviewer != proposer` and `reviewer != runner` — no self-review).
//! - Complete bidirectional set reconciliation against `FrozenStudyManifest.expected_trials`
//!   (rejects missing roots, duplicates, extra rows, skipped steps, missing raw evidence, and sealed leaks).
//! - Explicitly separate reporting of BOTH `row_weighted_delta` AND `project_equal_weight_delta`,
//!   each paired with its own 95% paired cluster bootstrap CI computed with the EXACT SAME estimand.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::research::lease::assert_receipt_status_admissible;
use crate::research::protocol::{ExpectedTrial, FrozenStudyManifest, ModelStudyArm, PreregisteredStudyContract};
use crate::research::runner::AttemptReceipt;
use crate::research::{ResearchError, ResearchErrorCode, canonical_serialize_sha256, is_lower_hex_64};

/// Exact aggregator version recorded alongside every review and claim citation.
pub const AGGREGATOR_VERSION_V1: &str = "prx-research-aggregator-v1";

/// Schema identifier for independent review artifacts.
pub const REVIEW_SCHEMA_V1: &str = "prx-research/review/v1";

/// Scientific conclusion state (strictly distinct from execution step state).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResearchConclusion {
    Supported,
    Refuted,
    Inconclusive,
    Invalid,
    Blocked,
    Revoked,
}

impl ResearchConclusion {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "SUPPORTED",
            Self::Refuted => "REFUTED",
            Self::Inconclusive => "INCONCLUSIVE",
            Self::Invalid => "INVALID",
            Self::Blocked => "BLOCKED",
            Self::Revoked => "REVOKED",
        }
    }
}

/// Explicitly named statistical estimand paired with its same-estimand bootstrap interval.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EstimandStats {
    pub estimand_name: String,
    pub unit: String,
    pub point_estimate: f64,
    pub ci_95_low: f64,
    pub ci_95_high: f64,
    pub denominator: usize,
    pub bootstrap_resamples: u32,
    pub bootstrap_seed: u64,
    pub same_estimand_verified: bool,
}

/// Stratified breakdown separating initially-solved from initially-unsolved control tasks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StratumBreakdown {
    pub initially_solved_pairs: usize,
    pub initially_solved_candidate_retained: usize,
    pub initially_unsolved_pairs: usize,
    pub initially_unsolved_candidate_fixed: usize,
}

/// Per-project paired summary used for transparent auditability and cluster bootstrap.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectPairSummary {
    pub project_id: String,
    pub paired_rows: usize,
    pub control_pass_rate: f64,
    pub candidate_pass_rate: f64,
    pub paired_delta: f64,
}

/// Immutable independent review artifact computed solely from verified raw receipts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewArtifact {
    pub schema: String,
    pub study_digest: String,
    pub revision: u32,
    pub proposer_id: String,
    pub runner_ids: Vec<String>,
    pub reviewer_id: String,
    pub aggregator_version: String,
    pub expected_trials_count: usize,
    pub admitted_receipts_count: usize,
    pub paired_rows_count: usize,
    pub project_clusters_count: usize,
    pub receipt_digests: Vec<String>,
    pub raw_rows_bundle_digest: String,
    pub row_weighted: EstimandStats,
    pub project_equal_weight: EstimandStats,
    pub strata: StratumBreakdown,
    pub per_project: Vec<ProjectPairSummary>,
    pub conclusion: ResearchConclusion,
    pub release_allowed: bool,
    pub reasons: Vec<String>,
    pub reviewed_at: String,
    pub review_digest: String,
}

impl ReviewArtifact {
    /// Compute canonical SHA-256 over all review fields except `review_digest`.
    pub fn compute_digest(&self) -> Result<String> {
        #[derive(Serialize)]
        struct Body<'a> {
            schema: &'a str,
            study_digest: &'a str,
            revision: u32,
            proposer_id: &'a str,
            runner_ids: &'a [String],
            reviewer_id: &'a str,
            aggregator_version: &'a str,
            expected_trials_count: usize,
            admitted_receipts_count: usize,
            paired_rows_count: usize,
            project_clusters_count: usize,
            receipt_digests: &'a [String],
            raw_rows_bundle_digest: &'a str,
            row_weighted: &'a EstimandStats,
            project_equal_weight: &'a EstimandStats,
            strata: &'a StratumBreakdown,
            per_project: &'a [ProjectPairSummary],
            conclusion: ResearchConclusion,
            release_allowed: bool,
            reasons: &'a [String],
            reviewed_at: &'a str,
        }
        canonical_serialize_sha256(&Body {
            schema: &self.schema,
            study_digest: &self.study_digest,
            revision: self.revision,
            proposer_id: &self.proposer_id,
            runner_ids: &self.runner_ids,
            reviewer_id: &self.reviewer_id,
            aggregator_version: &self.aggregator_version,
            expected_trials_count: self.expected_trials_count,
            admitted_receipts_count: self.admitted_receipts_count,
            paired_rows_count: self.paired_rows_count,
            project_clusters_count: self.project_clusters_count,
            receipt_digests: &self.receipt_digests,
            raw_rows_bundle_digest: &self.raw_rows_bundle_digest,
            row_weighted: &self.row_weighted,
            project_equal_weight: &self.project_equal_weight,
            strata: &self.strata,
            per_project: &self.per_project,
            conclusion: self.conclusion,
            release_allowed: self.release_allowed,
            reasons: &self.reasons,
            reviewed_at: &self.reviewed_at,
        })
    }

    /// Re-verify that `review_digest` matches the serialized fields and self-review did not occur.
    pub fn verify_integrity(&self) -> Result<()> {
        if self.schema != REVIEW_SCHEMA_V1 {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                format!("unsupported review schema `{}`", self.schema),
            )
            .into());
        }
        if self.reviewer_id.trim().is_empty()
            || self.reviewer_id == self.proposer_id
            || self.runner_ids.iter().any(|r| r == &self.reviewer_id)
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SelfReview,
                "review violates independent reviewer separation",
            )
            .into());
        }
        let expected = self.compute_digest()?;
        if self.review_digest != expected {
            return Err(ResearchError::new(
                ResearchErrorCode::ContractChainInvalid,
                "review_digest mismatch: review artifact was altered",
            )
            .with_mismatch(expected, self.review_digest.clone())
            .into());
        }
        Ok(())
    }
}

/// Independent reviewer verifying receipts against a frozen study manifest and running paired
/// cluster bootstrap statistics.
pub struct ResearchReviewer {
    reviewer_id: String,
    sealed_sentinels: BTreeSet<String>,
}

impl ResearchReviewer {
    #[must_use]
    pub fn new(reviewer_id: impl Into<String>, sealed_sentinels: BTreeSet<String>) -> Self {
        Self {
            reviewer_id: reviewer_id.into(),
            sealed_sentinels,
        }
    }

    /// Independently reconcile `receipts` against `manifest` and compute paired cluster statistics.
    pub fn review(
        &self,
        manifest: &FrozenStudyManifest,
        receipts: &[AttemptReceipt],
        reviewed_at: impl Into<String>,
    ) -> Result<ReviewArtifact> {
        let reviewed_at = reviewed_at.into();
        manifest.verify_frozen_integrity()?;

        // 1. Enforce strict independent reviewer identity (self-review banned!).
        let reviewer = self.reviewer_id.trim();
        if reviewer.is_empty() {
            return Err(ResearchError::new(ResearchErrorCode::SelfReview, "reviewer_id must not be empty").into());
        }
        if reviewer == manifest.draft.proposer.trim() {
            return Err(ResearchError::new(
                ResearchErrorCode::SelfReview,
                format!(
                    "reviewer `{reviewer}` cannot equal proposer `{}`",
                    manifest.draft.proposer
                ),
            )
            .into());
        }
        if !manifest
            .draft
            .allowed_reviewers
            .iter()
            .any(|allowed| allowed.trim() == reviewer)
        {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                format!("reviewer `{reviewer}` is not listed in study allowed_reviewers"),
            )
            .into());
        }

        // 2. Validate every receipt individually and check runner separation, digest, backend, and sentinels.
        let expected_by_id: BTreeMap<&str, &ExpectedTrial> = manifest
            .expected_trials
            .iter()
            .map(|t| (t.trial_id.as_str(), t))
            .collect();

        let mut seen_trial_ids: BTreeSet<&str> = BTreeSet::new();
        let mut by_trial_id: BTreeMap<&str, &AttemptReceipt> = BTreeMap::new();
        let mut runner_set: BTreeSet<String> = BTreeSet::new();
        let mut raw_rows_digests: Vec<String> = Vec::with_capacity(receipts.len());
        let mut receipt_digests: Vec<String> = Vec::with_capacity(receipts.len());

        for receipt in receipts {
            assert_receipt_status_admissible(&receipt.step_status)?;
            receipt.verify_integrity()?;
            if receipt.runner.trim() == reviewer {
                return Err(ResearchError::new(
                    ResearchErrorCode::SelfReview,
                    format!("reviewer `{reviewer}` cannot review receipts executed by itself"),
                )
                .into());
            }
            if receipt.study_digest != manifest.study_digest || receipt.revision != manifest.draft.revision {
                return Err(ResearchError::new(
                    ResearchErrorCode::BindingMismatch,
                    format!(
                        "receipt `{}` study_digest/revision does not match frozen manifest",
                        receipt.trial_id
                    ),
                )
                .into());
            }
            if !receipt
                .actual_backend
                .trim()
                .eq_ignore_ascii_case(manifest.draft.backend.trim())
            {
                return Err(ResearchError::new(
                    ResearchErrorCode::BindingMismatch,
                    format!(
                        "receipt `{}` backend `{}` != expected `{}`",
                        receipt.trial_id, receipt.actual_backend, manifest.draft.backend
                    ),
                )
                .into());
            }
            if !is_lower_hex_64(&receipt.raw_evidence_digest) || !is_lower_hex_64(&receipt.raw_rows_digest) {
                return Err(ResearchError::new(
                    ResearchErrorCode::ReceiptIncomplete,
                    format!("receipt `{}` missing raw evidence digests", receipt.trial_id),
                )
                .into());
            }
            if let Some(ref excerpt) = receipt.raw_output_excerpt
                && self
                    .sealed_sentinels
                    .iter()
                    .any(|marker| !marker.is_empty() && excerpt.contains(marker.as_str()))
            {
                return Err(ResearchError::new(
                    ResearchErrorCode::SealedLeakage,
                    format!("sealed leakage marker detected in receipt `{}`", receipt.trial_id),
                )
                .into());
            }

            let Some(expected_trial) = expected_by_id.get(receipt.trial_id.as_str()) else {
                return Err(ResearchError::new(
                    ResearchErrorCode::ReceiptIncomplete,
                    format!(
                        "unexpected extra trial `{}` not present in expected_trials",
                        receipt.trial_id
                    ),
                )
                .into());
            };
            if !seen_trial_ids.insert(receipt.trial_id.as_str()) {
                return Err(ResearchError::new(
                    ResearchErrorCode::ReceiptIncomplete,
                    format!("duplicate receipt for trial `{}`", receipt.trial_id),
                )
                .into());
            }
            if receipt.arm != expected_trial.arm
                || receipt.project != expected_trial.project
                || receipt.root != expected_trial.root
                || receipt.case != expected_trial.case
                || receipt.train_seed != expected_trial.train_seed
                || receipt.eval_seed != expected_trial.eval_seed
                || receipt.repeat != expected_trial.repeat
            {
                return Err(ResearchError::new(
                    ResearchErrorCode::BindingMismatch,
                    format!("receipt `{}` metadata disagrees with expected_trial", receipt.trial_id),
                )
                .into());
            }
            let expected_arm_spec = match receipt.arm {
                ModelStudyArm::Control => &manifest.draft.control,
                ModelStudyArm::Candidate => &manifest.draft.candidate,
            };
            if receipt.binding.model != expected_arm_spec.model_id
                || receipt.binding.semantic_digest != expected_arm_spec.semantic_digest
                || receipt.binding.weight_digest != expected_arm_spec.weight_digest
                || receipt.binding.plan_digest != expected_arm_spec.plan_digest
            {
                return Err(ResearchError::new(
                    ResearchErrorCode::BindingMismatch,
                    format!("receipt `{}` arm model/digest binding mismatch", receipt.trial_id),
                )
                .into());
            }

            runner_set.insert(receipt.runner.clone());
            receipt_digests.push(receipt.receipt_digest.clone());
            raw_rows_digests.push(receipt.raw_rows_digest.clone());
            by_trial_id.insert(receipt.trial_id.as_str(), receipt);
        }

        // 3. Complete bidirectional set diff against expected_trials (closes B09!).
        let missing: Vec<&str> = expected_by_id
            .keys()
            .copied()
            .filter(|id| !seen_trial_ids.contains(id))
            .collect();
        if !missing.is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::ReceiptIncomplete,
                format!(
                    "missing {} expected trial receipt(s): {}",
                    missing.len(),
                    missing.iter().take(5).copied().collect::<Vec<_>>().join(", ")
                ),
            )
            .into());
        }

        // 4. Pair Control and Candidate rows by exact pairing_key and group by project cluster.
        let mut pairs_by_key: BTreeMap<&str, (Option<bool>, Option<bool>, &str)> = BTreeMap::new();
        for trial in &manifest.expected_trials {
            let receipt = by_trial_id
                .get(trial.trial_id.as_str())
                .ok_or_else(|| ResearchError::new(ResearchErrorCode::ReceiptIncomplete, "missing paired receipt"))?;
            let entry = pairs_by_key
                .entry(trial.pairing_key.as_str())
                .or_insert((None, None, trial.project.as_str()));
            match trial.arm {
                ModelStudyArm::Control => entry.0 = Some(receipt.outcome_passed),
                ModelStudyArm::Candidate => entry.1 = Some(receipt.outcome_passed),
            }
        }

        let mut cluster_rows: BTreeMap<String, Vec<(bool, bool)>> = BTreeMap::new();
        for (ctrl_opt, cand_opt, project) in pairs_by_key.values() {
            let (Some(ctrl), Some(cand)) = (*ctrl_opt, *cand_opt) else {
                return Err(ResearchError::new(
                    ResearchErrorCode::ReceiptIncomplete,
                    "unpaired control/candidate trial detected",
                )
                .into());
            };
            cluster_rows
                .entry((*project).to_owned())
                .or_default()
                .push((ctrl, cand));
        }

        let (row_weighted, project_equal_weight, strata, per_project) = compute_paired_cluster_stats(
            &cluster_rows,
            manifest.draft.decision_rules.bootstrap_resamples,
            manifest.draft.decision_rules.bootstrap_seed,
            manifest.draft.decision_rules.confidence_level,
        )?;

        let mut reasons = Vec::new();
        let conclusion = if project_equal_weight.ci_95_low >= manifest.draft.decision_rules.min_gain_threshold {
            reasons.push(format!(
                "project_equal_weight 95% CI lower bound ({:.4}) >= min_gain_threshold ({:.4})",
                project_equal_weight.ci_95_low, manifest.draft.decision_rules.min_gain_threshold
            ));
            ResearchConclusion::Supported
        } else if project_equal_weight.ci_95_high < manifest.draft.decision_rules.non_inferiority_margin {
            reasons.push(format!(
                "project_equal_weight 95% CI upper bound ({:.4}) < non_inferiority_margin ({:.4})",
                project_equal_weight.ci_95_high, manifest.draft.decision_rules.non_inferiority_margin
            ));
            ResearchConclusion::Refuted
        } else {
            reasons.push(format!(
                "project_equal_weight 95% CI [{:.4}, {:.4}] spans decision boundary (non_inferiority={:.4}, min_gain={:.4})",
                project_equal_weight.ci_95_low,
                project_equal_weight.ci_95_high,
                manifest.draft.decision_rules.non_inferiority_margin,
                manifest.draft.decision_rules.min_gain_threshold
            ));
            ResearchConclusion::Inconclusive
        };

        receipt_digests.sort();
        raw_rows_digests.sort();
        let raw_rows_bundle_digest = canonical_serialize_sha256(&raw_rows_digests)?;

        let mut artifact = ReviewArtifact {
            schema: REVIEW_SCHEMA_V1.to_owned(),
            study_digest: manifest.study_digest.clone(),
            revision: manifest.draft.revision,
            proposer_id: manifest.draft.proposer.clone(),
            runner_ids: runner_set.into_iter().collect(),
            reviewer_id: reviewer.to_owned(),
            aggregator_version: AGGREGATOR_VERSION_V1.to_owned(),
            expected_trials_count: manifest.expected_trials.len(),
            admitted_receipts_count: receipts.len(),
            paired_rows_count: pairs_by_key.len(),
            project_clusters_count: cluster_rows.len(),
            receipt_digests,
            raw_rows_bundle_digest,
            row_weighted,
            project_equal_weight,
            strata,
            per_project,
            conclusion,
            // Review alone never grants production release; independent reproduction + approval required.
            release_allowed: false,
            reasons,
            reviewed_at,
            review_digest: String::new(),
        };
        artifact.review_digest = artifact.compute_digest()?;
        Ok(artifact)
    }
}

/// Compute BOTH `row_weighted_delta` and `project_equal_weight_delta` with same-estimand
/// deterministic paired cluster bootstrap CIs over project clusters.
pub fn compute_paired_cluster_stats(
    cluster_rows: &BTreeMap<String, Vec<(bool, bool)>>,
    bootstrap_resamples: u32,
    bootstrap_seed: u64,
    confidence_level: f64,
) -> Result<(EstimandStats, EstimandStats, StratumBreakdown, Vec<ProjectPairSummary>)> {
    if cluster_rows.is_empty() {
        return Err(ResearchError::new(
            ResearchErrorCode::ReceiptIncomplete,
            "cannot compute paired statistics over zero project clusters",
        )
        .into());
    }
    if bootstrap_resamples == 0 {
        return Err(ResearchError::new(ResearchErrorCode::SchemaInvalid, "bootstrap_resamples must be > 0").into());
    }

    let mut per_project = Vec::with_capacity(cluster_rows.len());
    let mut cluster_totals: Vec<(f64, usize)> = Vec::with_capacity(cluster_rows.len());
    let mut total_delta_sum = 0.0_f64;
    let mut total_pairs = 0usize;

    let mut initially_solved_pairs = 0usize;
    let mut initially_solved_candidate_retained = 0usize;
    let mut initially_unsolved_pairs = 0usize;
    let mut initially_unsolved_candidate_fixed = 0usize;

    for (project_id, rows) in cluster_rows {
        if rows.is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::ReceiptIncomplete,
                format!("project cluster `{project_id}` has zero paired rows"),
            )
            .into());
        }
        let n = rows.len();
        let mut ctrl_sum = 0.0_f64;
        let mut cand_sum = 0.0_f64;
        let mut delta_sum = 0.0_f64;
        for &(ctrl, cand) in rows {
            let c = if ctrl { 1.0 } else { 0.0 };
            let t = if cand { 1.0 } else { 0.0 };
            ctrl_sum += c;
            cand_sum += t;
            delta_sum += t - c;
            if ctrl {
                initially_solved_pairs = initially_solved_pairs.saturating_add(1);
                if cand {
                    initially_solved_candidate_retained = initially_solved_candidate_retained.saturating_add(1);
                }
            } else {
                initially_unsolved_pairs = initially_unsolved_pairs.saturating_add(1);
                if cand {
                    initially_unsolved_candidate_fixed = initially_unsolved_candidate_fixed.saturating_add(1);
                }
            }
        }
        let n_f = n as f64;
        per_project.push(ProjectPairSummary {
            project_id: project_id.clone(),
            paired_rows: n,
            control_pass_rate: ctrl_sum / n_f,
            candidate_pass_rate: cand_sum / n_f,
            paired_delta: delta_sum / n_f,
        });
        cluster_totals.push((delta_sum, n));
        total_delta_sum += delta_sum;
        total_pairs = total_pairs.saturating_add(n);
    }

    let num_clusters = cluster_totals.len();
    let row_weighted_point = total_delta_sum / (total_pairs as f64);
    let project_equal_point: f64 = per_project.iter().map(|p| p.paired_delta).sum::<f64>() / (num_clusters as f64);

    // Deterministic paired cluster bootstrap using SplitMix64.
    let resamples = usize::try_from(bootstrap_resamples).unwrap_or(10_000);
    let mut row_boot = Vec::with_capacity(resamples);
    let mut proj_boot = Vec::with_capacity(resamples);
    let mut rng = SplitMix64::new(bootstrap_seed);

    for _ in 0..resamples {
        let mut boot_delta_sum = 0.0_f64;
        let mut boot_row_count = 0usize;
        let mut boot_cluster_mean_sum = 0.0_f64;
        for _ in 0..num_clusters {
            let idx = rng.next_usize(num_clusters);
            if let Some(&(d_sum, n_rows)) = cluster_totals.get(idx) {
                boot_delta_sum += d_sum;
                boot_row_count = boot_row_count.saturating_add(n_rows);
                boot_cluster_mean_sum += d_sum / (n_rows as f64);
            }
        }
        let rw = if boot_row_count > 0 {
            boot_delta_sum / (boot_row_count as f64)
        } else {
            0.0
        };
        let pe = boot_cluster_mean_sum / (num_clusters as f64);
        row_boot.push(rw);
        proj_boot.push(pe);
    }

    let alpha = (1.0 - confidence_level).clamp(0.001, 0.5);
    let (rw_low, rw_high) = percentile_ci(&mut row_boot, alpha / 2.0, 1.0 - alpha / 2.0);
    let (pe_low, pe_high) = percentile_ci(&mut proj_boot, alpha / 2.0, 1.0 - alpha / 2.0);

    let row_weighted = EstimandStats {
        estimand_name: "row_weighted_delta".to_owned(),
        unit: "proportion".to_owned(),
        point_estimate: row_weighted_point,
        ci_95_low: rw_low,
        ci_95_high: rw_high,
        denominator: total_pairs,
        bootstrap_resamples,
        bootstrap_seed,
        same_estimand_verified: true,
    };
    let project_equal_weight = EstimandStats {
        estimand_name: "project_equal_weight_delta".to_owned(),
        unit: "proportion".to_owned(),
        point_estimate: project_equal_point,
        ci_95_low: pe_low,
        ci_95_high: pe_high,
        denominator: num_clusters,
        bootstrap_resamples,
        bootstrap_seed,
        same_estimand_verified: true,
    };
    let strata = StratumBreakdown {
        initially_solved_pairs,
        initially_solved_candidate_retained,
        initially_unsolved_pairs,
        initially_unsolved_candidate_fixed,
    };

    Ok((row_weighted, project_equal_weight, strata, per_project))
}

fn percentile_ci(samples: &mut [f64], low_q: f64, high_q: f64) -> (f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    samples.sort_by(f64::total_cmp);
    let last = samples.len().saturating_sub(1);
    let low_idx = ((low_q * (last as f64)).floor() as usize).min(last);
    let high_idx = ((high_q * (last as f64)).ceil() as usize).min(last);
    let low = samples.get(low_idx).copied().unwrap_or(0.0);
    let high = samples.get(high_idx).copied().unwrap_or(0.0);
    (low, high)
}

/// Pure-Rust deterministic SplitMix64 PRNG for reproducible cluster bootstrap resampling.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    const fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            return 0;
        }
        let b = u64::try_from(bound).unwrap_or(u64::MAX);
        usize::try_from(self.next_u64() % b).unwrap_or(0)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use crate::providers::tensvode::TensvodeBindingReceipt;
    use crate::research::lease::ResearchStepState;
    use crate::research::protocol::tests::sample_study_draft;

    pub(crate) fn make_admitted_receipts(
        manifest: &FrozenStudyManifest,
        runner: &str,
        outcome_fn: impl Fn(&ExpectedTrial) -> bool,
    ) -> Vec<AttemptReceipt> {
        let mut out = Vec::new();
        for trial in &manifest.expected_trials {
            let arm_spec = match trial.arm {
                ModelStudyArm::Control => &manifest.draft.control,
                ModelStudyArm::Candidate => &manifest.draft.candidate,
            };
            let mut r = AttemptReceipt {
                schema: "prx-research/attempt-receipt/v1".to_owned(),
                study_digest: manifest.study_digest.clone(),
                revision: manifest.draft.revision,
                trial_id: trial.trial_id.clone(),
                attempt_id: format!("{}:{}:1", manifest.study_digest, trial.trial_id),
                arm: trial.arm,
                project: trial.project.clone(),
                root: trial.root.clone(),
                case: trial.case.clone(),
                train_seed: trial.train_seed,
                eval_seed: trial.eval_seed,
                repeat: trial.repeat,
                expected_epoch: 1,
                observed_epoch: 1,
                runner: runner.to_owned(),
                actual_backend: manifest.draft.backend.clone(),
                executed_nodes: 3,
                spent_minor_units: 0,
                outstanding_minor_units: 0,
                binding: TensvodeBindingReceipt {
                    j1_run_id: "j1-1".to_owned(),
                    endpoint: "http://127.0.0.1:18080/v1".to_owned(),
                    model: arm_spec.model_id.clone(),
                    adapter: arm_spec.adapter_id.clone(),
                    chat_template: arm_spec.chat_template_sha256.clone(),
                    tokenizer_sha256: arm_spec.tokenizer_sha256.clone(),
                    semantic_digest: arm_spec.semantic_digest.clone(),
                    plan_digest: arm_spec.plan_digest.clone(),
                    weight_digest: arm_spec.weight_digest.clone(),
                    actual_backend: manifest.draft.backend.clone(),
                    snapshot_id: arm_spec.snapshot_id.clone(),
                    generation: 1,
                    compose_graph_sha256: None,
                    jev_head_sha256: None,
                    quant_codec: None,
                    abliteration_patch_sha256: None,
                    verified_at: "2026-12-15T12:00:00Z".to_owned(),
                },
                raw_evidence_digest: "a".repeat(64),
                raw_rows_digest: "b".repeat(64),
                outcome_passed: outcome_fn(trial),
                step_status: ResearchStepState::Admitted.as_str().to_owned(),
                prerequisite_receipt_digests: Vec::new(),
                raw_output_excerpt: Some("verified".to_owned()),
                recorded_at: "2026-12-15T12:05:00Z".to_owned(),
                receipt_digest: String::new(),
            };
            r.receipt_digest = r.compute_digest().expect("digest");
            out.push(r);
        }
        out
    }

    #[test]
    fn b08_195_rows_20_clusters_separates_row_weighted_27_69pp_from_project_equal_3_50pp() {
        // Exact B08 vector: 195 paired rows across 20 project clusters:
        // - proj-00: 100 rows (+50 net wins -> +0.50)
        // - proj-01: 20 rows (+4 net wins -> +0.20)
        // - proj-02..=proj-16 (15 projects): 4 rows each (60 rows, 0 net wins)
        // - proj-17..=proj-19 (3 projects): 5 rows each (15 rows, 0 net wins)
        // Total = 100 + 20 + 60 + 15 = 195 rows; total wins = 54 -> 54/195 = 27.6923% (27.69 pp).
        // Project equal weight = (0.50 + 0.20 + 18 * 0.0) / 20 = 0.0350 (3.50 pp).
        let mut clusters: BTreeMap<String, Vec<(bool, bool)>> = BTreeMap::new();
        let mut p0 = vec![(false, true); 50];
        p0.extend(vec![(false, false); 50]);
        clusters.insert("proj-00".to_owned(), p0);

        let mut p1 = vec![(false, true); 4];
        p1.extend(vec![(false, false); 16]);
        clusters.insert("proj-01".to_owned(), p1);

        for i in 2..17 {
            clusters.insert(format!("proj-{i:02}"), vec![(false, false); 4]);
        }
        for i in 17..20 {
            clusters.insert(format!("proj-{i:02}"), vec![(false, false); 5]);
        }

        let (rw, pe, _strata, per_proj) =
            compute_paired_cluster_stats(&clusters, 10_000, 20_261_215, 0.95).expect("stats");
        assert_eq!(per_proj.len(), 20);
        assert_eq!(rw.denominator, 195);
        assert_eq!(pe.denominator, 20);
        assert!(rw.point_estimate.mul_add(100.0, -27.692_307_692_3).abs() < 1e-4);
        assert!(pe.point_estimate.mul_add(100.0, -3.50).abs() < 1e-9);
        assert!(rw.same_estimand_verified);
        assert!(pe.same_estimand_verified);
        // Same-estimand CIs: project_equal CI must surround 3.50 pp (NOT 27.69 pp!), and reject 5pp gain!
        assert!(pe.ci_95_low <= pe.point_estimate && pe.point_estimate <= pe.ci_95_high);
        assert!(pe.ci_95_low < 0.05, "5pp threshold must NOT be declared supported");
    }

    #[test]
    fn t_b2_06_pos_and_neg_independent_review_and_b09_b10_guards() {
        let manifest = sample_study_draft()
            .freeze("2026-12-15T12:00:00Z", None, None)
            .expect("freeze");
        let receipts = make_admitted_receipts(&manifest, "worker-exec-1", |t| t.arm == ModelStudyArm::Candidate);

        let reviewer = ResearchReviewer::new("independent-reviewer", BTreeSet::from(["SEALED_TOKEN_X".to_owned()]));
        let review = reviewer
            .review(&manifest, &receipts, "2026-12-15T12:10:00Z")
            .expect("valid review");
        review.verify_integrity().expect("integrity ok");
        assert_eq!(review.conclusion, ResearchConclusion::Supported);
        assert_eq!(review.project_equal_weight.point_estimate, 1.0);
        assert_eq!(review.row_weighted.point_estimate, 1.0);
        assert!(!review.release_allowed);

        // Self-review (reviewer == runner) rejected!
        let mut draft_with_runner_reviewer = sample_study_draft();
        draft_with_runner_reviewer
            .allowed_reviewers
            .push("worker-exec-1".to_owned());
        let manifest_sr = draft_with_runner_reviewer
            .freeze("2026-12-15T12:00:00Z", None, None)
            .expect("freeze");
        let receipts_sr = make_admitted_receipts(&manifest_sr, "worker-exec-1", |_| true);
        let self_rev = ResearchReviewer::new("worker-exec-1", BTreeSet::new());
        let sr_err = self_rev
            .review(&manifest_sr, &receipts_sr, "2026-12-15T12:10:00Z")
            .expect_err("self review must fail");
        assert!(sr_err.to_string().contains("SELF_REVIEW"));

        // B09: missing trial receipt rejected!
        let missing_one = &receipts[..receipts.len() - 1];
        assert!(reviewer.review(&manifest, missing_one, "2026-12-15T12:10:00Z").is_err());

        // B09: duplicate trial receipt rejected!
        let mut dup = receipts.clone();
        dup.pop();
        dup.push(receipts[0].clone());
        assert!(reviewer.review(&manifest, &dup, "2026-12-15T12:10:00Z").is_err());

        // B10: skipped status rejected!
        let mut skipped = receipts.clone();
        skipped[0].step_status = "SKIPPED".to_owned();
        skipped[0].receipt_digest = skipped[0].compute_digest().expect("recompute");
        assert!(reviewer.review(&manifest, &skipped, "2026-12-15T12:10:00Z").is_err());

        // B10: sealed leakage marker in excerpt rejected!
        let mut leaked = receipts;
        leaked[0].raw_output_excerpt = Some("leaked SEALED_TOKEN_X".to_owned());
        leaked[0].receipt_digest = leaked[0].compute_digest().expect("recompute");
        assert!(reviewer.review(&manifest, &leaked, "2026-12-15T12:10:00Z").is_err());
    }
}
