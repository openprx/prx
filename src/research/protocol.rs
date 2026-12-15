//! B2.03 Preregistration & Frozen Study Manifest.
//!
//! Decoupled completely from `SkillId`. Extracts a SkillId-free [`PreregisteredStudyContract`]
//! trait reusable by both `ModelStudyDraft` / `FrozenStudyManifest` and the existing skill
//! lifecycle `StudyManifest`.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};
use chrono::DateTime;
use serde::{Deserialize, Serialize};

use crate::research::sources::{HypothesisRegistry, SourceCatalog};
use crate::research::{
    BASELINE_CONTEXT_TOKENS, ResearchError, ResearchErrorCode, canonical_serialize_sha256, is_lower_hex_64,
};
use crate::self_system::evolution::tv_contracts::TvSplitKind;

/// Schema identifier for frozen model research studies.
pub const MODEL_STUDY_SCHEMA_V1: &str = "prx-research/model-study/v1";

/// SkillId-free verification interface shared by model research studies and skill lifecycle studies.
pub trait PreregisteredStudyContract {
    /// Canonical SHA-256 digest uniquely identifying the frozen study specification.
    fn frozen_study_digest(&self) -> Result<String>;
    /// Deterministic ordered list of expected trial identifiers.
    fn expected_trial_ids(&self) -> Vec<String>;
    /// Returns `true` if this study is a confirmatory evaluation.
    fn is_confirmatory_phase(&self) -> bool;
    /// Verify that a persisted manifest has not mutated after freezing.
    fn verify_frozen_integrity(&self) -> Result<()>;
}

/// Phase separating exploratory development studies from confirmatory blind evaluations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelStudyPhase {
    Dev,
    Confirmatory,
}

/// Experimental arm within a paired trial.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelStudyArm {
    Control,
    Candidate,
}

impl ModelStudyArm {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::Candidate => "candidate",
        }
    }
}

/// Pinned model/adapter/plan/weight identity for a study arm.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateArtifactSpec {
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_id: Option<String>,
    pub chat_template_sha256: String,
    pub tokenizer_sha256: String,
    pub semantic_digest: String,
    pub plan_digest: String,
    pub weight_digest: String,
    pub snapshot_id: String,
    #[serde(default = "default_context_length")]
    pub context_length: u64,
}

const fn default_context_length() -> u64 {
    BASELINE_CONTEXT_TOKENS
}

impl CandidateArtifactSpec {
    pub fn validate(&self, label: &str) -> Result<()> {
        if self.model_id.trim().is_empty() || self.snapshot_id.trim().is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                format!("{label} requires non-empty model_id and snapshot_id"),
            )
            .into());
        }
        if self.context_length == 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                format!("{label} context_length must be > 0"),
            )
            .into());
        }
        for (field, value) in [
            ("chat_template_sha256", self.chat_template_sha256.as_str()),
            ("tokenizer_sha256", self.tokenizer_sha256.as_str()),
            ("semantic_digest", self.semantic_digest.as_str()),
            ("plan_digest", self.plan_digest.as_str()),
            ("weight_digest", self.weight_digest.as_str()),
        ] {
            if !is_lower_hex_64(value) {
                return Err(ResearchError::new(
                    ResearchErrorCode::SchemaInvalid,
                    format!("{label}.{field} must be 64-char lowercase hex"),
                )
                .with_field(format!("{label}.{field}"))
                .into());
            }
        }
        Ok(())
    }
}

/// Single root task and its case identifiers within a project cluster.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StudyRootSpec {
    pub root_task_id: String,
    pub cases: Vec<String>,
    #[serde(default)]
    pub is_hard_task: bool,
    pub split: TvSplitKind,
}

/// Project cluster grouping related root tasks for project-equal-weight statistical inference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StudyProjectSpec {
    pub project_id: String,
    pub roots: Vec<StudyRootSpec>,
}

/// Budget and resource limits attached to a study (paid budget defaults to `0`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StudyBudgetPolicy {
    pub currency: String,
    pub paid_allowed: bool,
    pub max_cost_minor_units: u64,
    pub max_gpu_seconds: u64,
    pub max_wall_seconds: u64,
    pub max_rounds: u32,
}

impl Default for StudyBudgetPolicy {
    fn default() -> Self {
        Self {
            currency: "USD".to_owned(),
            paid_allowed: false,
            max_cost_minor_units: 0,
            max_gpu_seconds: 0,
            max_wall_seconds: 3600,
            max_rounds: 3,
        }
    }
}

impl StudyBudgetPolicy {
    pub fn validate(&self) -> Result<()> {
        if self.currency.trim().is_empty() {
            return Err(
                ResearchError::new(ResearchErrorCode::SchemaInvalid, "budget currency must not be empty").into(),
            );
        }
        if !self.paid_allowed && self.max_cost_minor_units > 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::BudgetExceeded,
                "max_cost_minor_units must be 0 when paid_allowed is false",
            )
            .with_field("budget.max_cost_minor_units")
            .into());
        }
        if self.max_wall_seconds == 0 || self.max_rounds == 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "max_wall_seconds and max_rounds must be > 0",
            )
            .into());
        }
        Ok(())
    }
}

/// Preregistered statistical decision rule frozen prior to execution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StudyDecisionRules {
    pub primary_metric: String,
    pub non_inferiority_margin: f64,
    pub min_gain_threshold: f64,
    pub bootstrap_resamples: u32,
    pub bootstrap_seed: u64,
    pub confidence_level: f64,
}

impl StudyDecisionRules {
    pub fn validate(&self) -> Result<()> {
        if self.primary_metric.trim().is_empty() {
            return Err(
                ResearchError::new(ResearchErrorCode::SchemaInvalid, "primary_metric must not be empty").into(),
            );
        }
        if !self.non_inferiority_margin.is_finite()
            || !self.min_gain_threshold.is_finite()
            || !self.confidence_level.is_finite()
            || self.confidence_level <= 0.5
            || self.confidence_level >= 1.0
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "decision rule numeric thresholds must be finite with 0.5 < confidence_level < 1.0",
            )
            .into());
        }
        if self.bootstrap_resamples < 100 {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "bootstrap_resamples must be >= 100 (recommended 10,000)",
            )
            .into());
        }
        Ok(())
    }
}

/// Mutable draft study protocol before preregistration freeze.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelStudyDraft {
    pub schema: String,
    pub study_id: String,
    pub revision: u32,
    pub tenant: String,
    pub phase: ModelStudyPhase,
    pub hypothesis_digest: String,
    pub source_digests: Vec<String>,
    pub proposer: String,
    pub allowed_reviewers: Vec<String>,
    pub control: CandidateArtifactSpec,
    pub candidate: CandidateArtifactSpec,
    pub allowed_diff_axes: Vec<String>,
    pub backend: String,
    pub split: TvSplitKind,
    pub projects: Vec<StudyProjectSpec>,
    pub train_seeds: Vec<u64>,
    pub eval_seeds: Vec<u64>,
    pub repeats: u32,
    pub budget: StudyBudgetPolicy,
    pub decision_rules: StudyDecisionRules,
    pub stopping_rules: Vec<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_study_digest: Option<String>,
}

/// Deterministic, completely enumerated trial entry inside a frozen study manifest.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedTrial {
    pub trial_id: String,
    pub revision: u32,
    pub arm: ModelStudyArm,
    pub project: String,
    pub root: String,
    pub case: String,
    pub train_seed: u64,
    pub eval_seed: u64,
    pub repeat: u32,
    pub pairing_key: String,
}

/// Immutable preregistered study manifest whose `expected_trials` and `study_digest` are sealed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenStudyManifest {
    pub draft: ModelStudyDraft,
    pub expected_trials: Vec<ExpectedTrial>,
    pub expected_trials_digest: String,
    pub study_digest: String,
    pub frozen_at: String,
}

impl ModelStudyDraft {
    /// Validate every field of the draft protocol prior to freezing.
    pub fn validate(&self) -> Result<()> {
        if self.schema != MODEL_STUDY_SCHEMA_V1 {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                format!("unsupported model study schema `{}`", self.schema),
            )
            .into());
        }
        for (name, val) in [
            ("study_id", self.study_id.as_str()),
            ("tenant", self.tenant.as_str()),
            ("proposer", self.proposer.as_str()),
            ("backend", self.backend.as_str()),
        ] {
            if val.trim().is_empty() {
                return Err(ResearchError::new(
                    ResearchErrorCode::SchemaInvalid,
                    format!("study field `{name}` must not be empty"),
                )
                .with_field(name)
                .into());
            }
        }
        if self.revision == 0 {
            return Err(ResearchError::new(ResearchErrorCode::SchemaInvalid, "study revision must be >= 1").into());
        }
        DateTime::parse_from_rfc3339(&self.created_at).map_err(|err| {
            ResearchError::new(ResearchErrorCode::SchemaInvalid, format!("invalid created_at: {err}"))
        })?;
        if !is_lower_hex_64(&self.hypothesis_digest) {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "hypothesis_digest must be 64-char lowercase hex",
            )
            .with_field("hypothesis_digest")
            .into());
        }
        if self.source_digests.is_empty() || !self.source_digests.iter().all(|d| is_lower_hex_64(d)) {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "source_digests must contain at least one valid 64-char lowercase hex digest",
            )
            .with_field("source_digests")
            .into());
        }
        if self.allowed_reviewers.is_empty()
            || self
                .allowed_reviewers
                .iter()
                .any(|r| r.trim().is_empty() || r.trim() == self.proposer.trim())
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SelfReview,
                "allowed_reviewers must be non-empty and must exclude proposer",
            )
            .with_field("allowed_reviewers")
            .into());
        }
        self.control.validate("control")?;
        self.candidate.validate("candidate")?;
        if self.control.semantic_digest == self.candidate.semantic_digest
            && self.control.weight_digest == self.candidate.weight_digest
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "control and candidate must not have identical semantic_digest and weight_digest",
            )
            .into());
        }
        if self.allowed_diff_axes.is_empty() || self.allowed_diff_axes.iter().any(|a| a.trim().is_empty()) {
            return Err(
                ResearchError::new(ResearchErrorCode::SchemaInvalid, "allowed_diff_axes must be non-empty").into(),
            );
        }
        if self.train_seeds.is_empty() || self.eval_seeds.is_empty() || self.repeats == 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "train_seeds, eval_seeds must be non-empty and repeats must be >= 1",
            )
            .into());
        }
        let unique_train: BTreeSet<u64> = self.train_seeds.iter().copied().collect();
        let unique_eval: BTreeSet<u64> = self.eval_seeds.iter().copied().collect();
        if unique_train.len() != self.train_seeds.len() || unique_eval.len() != self.eval_seeds.len() {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "train_seeds and eval_seeds must not contain duplicate values",
            )
            .into());
        }
        if self.projects.is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "study requires at least one project cluster",
            )
            .into());
        }
        let mut seen_projects = BTreeSet::new();
        for project in &self.projects {
            if project.project_id.trim().is_empty() || !seen_projects.insert(project.project_id.as_str()) {
                return Err(ResearchError::new(
                    ResearchErrorCode::SchemaInvalid,
                    format!("invalid or duplicate project_id `{}`", project.project_id),
                )
                .into());
            }
            if project.roots.is_empty() {
                return Err(ResearchError::new(
                    ResearchErrorCode::SchemaInvalid,
                    format!("project `{}` must declare at least one root task", project.project_id),
                )
                .into());
            }
            let mut seen_roots = BTreeSet::new();
            for root in &project.roots {
                if root.root_task_id.trim().is_empty() || !seen_roots.insert(root.root_task_id.as_str()) {
                    return Err(ResearchError::new(
                        ResearchErrorCode::SchemaInvalid,
                        format!("invalid or duplicate root_task_id `{}`", root.root_task_id),
                    )
                    .into());
                }
                if root.split != self.split {
                    return Err(ResearchError::new(
                        ResearchErrorCode::HoldoutExposed,
                        format!(
                            "root `{}` split `{}` does not match study split `{}`",
                            root.root_task_id,
                            root.split.as_str(),
                            self.split.as_str()
                        ),
                    )
                    .into());
                }
                if root.cases.is_empty() {
                    return Err(ResearchError::new(
                        ResearchErrorCode::SchemaInvalid,
                        format!("root `{}` must declare at least one case", root.root_task_id),
                    )
                    .into());
                }
                let mut seen_cases = BTreeSet::new();
                for case in &root.cases {
                    if case.trim().is_empty() || !seen_cases.insert(case.as_str()) {
                        return Err(ResearchError::new(
                            ResearchErrorCode::SchemaInvalid,
                            format!("invalid or duplicate case `{case}` in root `{}`", root.root_task_id),
                        )
                        .into());
                    }
                }
            }
        }
        if self.phase == ModelStudyPhase::Confirmatory && self.split == TvSplitKind::Train {
            return Err(ResearchError::new(
                ResearchErrorCode::HoldoutExposed,
                "confirmatory study cannot evaluate on the train split",
            )
            .into());
        }
        self.budget.validate()?;
        self.decision_rules.validate()?;
        if self.stopping_rules.is_empty() || self.stopping_rules.iter().any(|s| s.trim().is_empty()) {
            return Err(
                ResearchError::new(ResearchErrorCode::SchemaInvalid, "stopping_rules must be non-empty").into(),
            );
        }
        if let Some(ref parent) = self.parent_study_digest
            && !is_lower_hex_64(parent)
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "parent_study_digest must be 64-char lowercase hex",
            )
            .into());
        }
        Ok(())
    }

    /// Deterministically enumerate the complete sorted `expected_trials` table.
    pub fn enumerate_expected_trials(&self) -> Vec<ExpectedTrial> {
        let mut projects: Vec<&StudyProjectSpec> = self.projects.iter().collect();
        projects.sort_by(|a, b| a.project_id.cmp(&b.project_id));

        let mut train_seeds = self.train_seeds.clone();
        train_seeds.sort_unstable();
        let mut eval_seeds = self.eval_seeds.clone();
        eval_seeds.sort_unstable();

        let mut trials = Vec::new();
        for project in projects {
            let mut roots: Vec<&StudyRootSpec> = project.roots.iter().collect();
            roots.sort_by(|a, b| a.root_task_id.cmp(&b.root_task_id));
            for root in roots {
                let mut cases: Vec<&String> = root.cases.iter().collect();
                cases.sort();
                for case in cases {
                    for &train_seed in &train_seeds {
                        for &eval_seed in &eval_seeds {
                            for repeat in 0..self.repeats {
                                let pairing_key = format!(
                                    "r{}|{}|{}|{}|ts{}|es{}|rep{}",
                                    self.revision,
                                    project.project_id,
                                    root.root_task_id,
                                    case,
                                    train_seed,
                                    eval_seed,
                                    repeat
                                );
                                for arm in [ModelStudyArm::Control, ModelStudyArm::Candidate] {
                                    let trial_id = format!("{}|{}", pairing_key, arm.as_str());
                                    trials.push(ExpectedTrial {
                                        trial_id,
                                        revision: self.revision,
                                        arm,
                                        project: project.project_id.clone(),
                                        root: root.root_task_id.clone(),
                                        case: (*case).clone(),
                                        train_seed,
                                        eval_seed,
                                        repeat,
                                        pairing_key: pairing_key.clone(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        trials
    }

    /// Freeze this draft into an immutable [`FrozenStudyManifest`], optionally verifying its
    /// source and hypothesis provenance against the registries.
    pub fn freeze(
        self,
        frozen_at: impl Into<String>,
        sources: Option<&SourceCatalog>,
        hypotheses: Option<&HypothesisRegistry>,
    ) -> Result<FrozenStudyManifest> {
        let frozen_at = frozen_at.into();
        DateTime::parse_from_rfc3339(&frozen_at)
            .map_err(|err| ResearchError::new(ResearchErrorCode::SchemaInvalid, format!("invalid frozen_at: {err}")))?;
        self.validate()?;
        if let (Some(src_cat), Some(hyp_reg)) = (sources, hypotheses) {
            let hyp = hyp_reg.get_by_digest(&self.hypothesis_digest).ok_or_else(|| {
                ResearchError::new(
                    ResearchErrorCode::ParentDependency,
                    "study hypothesis_digest is not registered in HypothesisRegistry",
                )
            })?;
            hyp.validate_for_confirmation(src_cat)?;
            for digest in &self.source_digests {
                if src_cat.get_by_digest(digest).is_none() {
                    return Err(ResearchError::new(
                        ResearchErrorCode::ParentDependency,
                        format!("study source_digest `{digest}` is not registered in SourceCatalog"),
                    )
                    .into());
                }
            }
        }

        let expected_trials = self.enumerate_expected_trials();
        let expected_trials_digest = canonical_serialize_sha256(&expected_trials)?;
        #[derive(Serialize)]
        struct DigestBody<'a> {
            draft: &'a ModelStudyDraft,
            expected_trials_digest: &'a str,
        }
        let study_digest = canonical_serialize_sha256(&DigestBody {
            draft: &self,
            expected_trials_digest: &expected_trials_digest,
        })?;
        let manifest = FrozenStudyManifest {
            draft: self,
            expected_trials,
            expected_trials_digest,
            study_digest,
            frozen_at,
        };
        manifest.verify_frozen_integrity()?;
        Ok(manifest)
    }
}

impl FrozenStudyManifest {
    /// Reject any attempt to mutate metrics, candidates, hard tasks, or trial set after freeze.
    pub fn assert_matches_frozen(&self, candidate_manifest: &Self) -> Result<()> {
        self.verify_frozen_integrity()?;
        candidate_manifest.verify_frozen_integrity()?;
        if self.study_digest != candidate_manifest.study_digest
            || self.expected_trials_digest != candidate_manifest.expected_trials_digest
            || self.draft.decision_rules != candidate_manifest.draft.decision_rules
            || self.draft.candidate != candidate_manifest.draft.candidate
            || self.draft.control != candidate_manifest.draft.control
        {
            return Err(ResearchError::new(
                ResearchErrorCode::ImmutableViolation,
                "frozen study manifest cannot be mutated in place; fork a new revision instead",
            )
            .with_mismatch(self.study_digest.clone(), candidate_manifest.study_digest.clone())
            .into());
        }
        Ok(())
    }

    /// Fork a new study revision from this frozen manifest (the only permitted way to change
    /// metrics, candidates, or tasks), recording `parent_study_digest` and advancing `revision`.
    pub fn fork_revision<F>(&self, frozen_at: impl Into<String>, mutate: F) -> Result<Self>
    where
        F: FnOnce(&mut ModelStudyDraft),
    {
        self.verify_frozen_integrity()?;
        let mut next_draft = self.draft.clone();
        next_draft.revision = self
            .draft
            .revision
            .checked_add(1)
            .context("study revision counter overflow")?;
        next_draft.parent_study_digest = Some(self.study_digest.clone());
        mutate(&mut next_draft);
        if next_draft.revision <= self.draft.revision {
            bail!("forked revision must strictly increase revision number");
        }
        next_draft.freeze(frozen_at, None, None)
    }
}

impl PreregisteredStudyContract for FrozenStudyManifest {
    fn frozen_study_digest(&self) -> Result<String> {
        self.verify_frozen_integrity()?;
        Ok(self.study_digest.clone())
    }

    fn expected_trial_ids(&self) -> Vec<String> {
        self.expected_trials.iter().map(|t| t.trial_id.clone()).collect()
    }

    fn is_confirmatory_phase(&self) -> bool {
        self.draft.phase == ModelStudyPhase::Confirmatory
    }

    fn verify_frozen_integrity(&self) -> Result<()> {
        self.draft.validate()?;
        let recomputed_trials = self.draft.enumerate_expected_trials();
        if self.expected_trials != recomputed_trials {
            return Err(ResearchError::new(
                ResearchErrorCode::ImmutableViolation,
                "frozen expected_trials were altered or truncated after freeze",
            )
            .with_field("expected_trials")
            .into());
        }
        let recomputed_trials_digest = canonical_serialize_sha256(&recomputed_trials)?;
        if self.expected_trials_digest != recomputed_trials_digest {
            return Err(ResearchError::new(
                ResearchErrorCode::ImmutableViolation,
                "expected_trials_digest does not match enumerated expected_trials",
            )
            .with_mismatch(recomputed_trials_digest, self.expected_trials_digest.clone())
            .into());
        }
        #[derive(Serialize)]
        struct DigestBody<'a> {
            draft: &'a ModelStudyDraft,
            expected_trials_digest: &'a str,
        }
        let recomputed_study_digest = canonical_serialize_sha256(&DigestBody {
            draft: &self.draft,
            expected_trials_digest: &self.expected_trials_digest,
        })?;
        if self.study_digest != recomputed_study_digest {
            return Err(ResearchError::new(
                ResearchErrorCode::ImmutableViolation,
                "frozen study_digest mismatch: manifest was modified after freeze",
            )
            .with_mismatch(recomputed_study_digest, self.study_digest.clone())
            .into());
        }
        Ok(())
    }
}

/// Bridge implementing the SkillId-free [`PreregisteredStudyContract`] for the existing
/// skill lifecycle [`crate::skills::lifecycle::study::StudyManifest`] without coupling
/// model studies to `SkillId`.
impl PreregisteredStudyContract for crate::skills::lifecycle::study::StudyManifest {
    fn frozen_study_digest(&self) -> Result<String> {
        self.sha256()
    }

    fn expected_trial_ids(&self) -> Vec<String> {
        let mut ids = Vec::with_capacity(self.pairs.len().saturating_mul(2));
        for pair in &self.pairs {
            ids.push(pair.stage_id(pair.first_arm));
            ids.push(pair.stage_id(pair.first_arm.other()));
        }
        ids
    }

    fn is_confirmatory_phase(&self) -> bool {
        self.protocol.phase == crate::skills::lifecycle::study::StudyPhase::Confirmatory
    }

    fn verify_frozen_integrity(&self) -> Result<()> {
        self.validate()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;

    const HEX_1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const HEX_2: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const HEX_3: &str = "3333333333333333333333333333333333333333333333333333333333333333";
    const HEX_4: &str = "4444444444444444444444444444444444444444444444444444444444444444";
    const HEX_5: &str = "5555555555555555555555555555555555555555555555555555555555555555";
    const HEX_6: &str = "6666666666666666666666666666666666666666666666666666666666666666";

    pub(crate) fn sample_study_draft() -> ModelStudyDraft {
        ModelStudyDraft {
            schema: MODEL_STUDY_SCHEMA_V1.to_owned(),
            study_id: "study-moe-prune-01".to_owned(),
            revision: 1,
            tenant: "tenant-alpha".to_owned(),
            phase: ModelStudyPhase::Dev,
            hypothesis_digest: HEX_1.to_owned(),
            source_digests: vec![HEX_2.to_owned()],
            proposer: "planner-agent".to_owned(),
            allowed_reviewers: vec!["independent-reviewer".to_owned()],
            control: CandidateArtifactSpec {
                model_id: "qwen4-parent".to_owned(),
                adapter_id: None,
                chat_template_sha256: HEX_3.to_owned(),
                tokenizer_sha256: HEX_4.to_owned(),
                semantic_digest: HEX_1.to_owned(),
                plan_digest: HEX_2.to_owned(),
                weight_digest: HEX_3.to_owned(),
                snapshot_id: "snap-ctrl-1".to_owned(),
                context_length: BASELINE_CONTEXT_TOKENS,
            },
            candidate: CandidateArtifactSpec {
                model_id: "qwen4-pruned-k2".to_owned(),
                adapter_id: Some("lora-recover-v1".to_owned()),
                chat_template_sha256: HEX_3.to_owned(),
                tokenizer_sha256: HEX_4.to_owned(),
                semantic_digest: HEX_5.to_owned(),
                plan_digest: HEX_6.to_owned(),
                weight_digest: HEX_5.to_owned(),
                snapshot_id: "snap-cand-1".to_owned(),
                context_length: BASELINE_CONTEXT_TOKENS,
            },
            allowed_diff_axes: vec!["expert_subset".to_owned()],
            backend: "metal".to_owned(),
            split: TvSplitKind::Validation,
            projects: vec![
                StudyProjectSpec {
                    project_id: "proj-a".to_owned(),
                    roots: vec![StudyRootSpec {
                        root_task_id: "root-easy".to_owned(),
                        cases: vec!["c1".to_owned(), "c2".to_owned()],
                        is_hard_task: false,
                        split: TvSplitKind::Validation,
                    }],
                },
                StudyProjectSpec {
                    project_id: "proj-b".to_owned(),
                    roots: vec![StudyRootSpec {
                        root_task_id: "root-hard".to_owned(),
                        cases: vec!["c1".to_owned()],
                        is_hard_task: true,
                        split: TvSplitKind::Validation,
                    }],
                },
            ],
            train_seeds: vec![41, 42],
            eval_seeds: vec![7],
            repeats: 1,
            budget: StudyBudgetPolicy::default(),
            decision_rules: StudyDecisionRules {
                primary_metric: "project_equal_weight_delta".to_owned(),
                non_inferiority_margin: -0.01,
                min_gain_threshold: 0.05,
                bootstrap_resamples: 10_000,
                bootstrap_seed: 20_261_215,
                confidence_level: 0.95,
            },
            stopping_rules: vec!["budget_exhausted".to_owned(), "max_rounds_3".to_owned()],
            created_at: "2026-12-15T12:00:00Z".to_owned(),
            parent_study_digest: None,
        }
    }

    #[test]
    fn t_b2_03_pos_freezes_expected_trials_deterministically_and_forks_cleanly() {
        let draft = sample_study_draft();
        let frozen = draft.freeze("2026-12-15T12:01:00Z", None, None).expect("freeze draft");
        // 3 cases total (2 in proj-a + 1 in proj-b) * 2 train_seeds * 1 eval_seed * 1 repeat * 2 arms = 12 trials.
        assert_eq!(frozen.expected_trials.len(), 12);
        assert_eq!(frozen.expected_trial_ids().len(), 12);
        assert!(is_lower_hex_64(&frozen.study_digest));
        assert_eq!(frozen.draft.control.context_length, 1_048_576);
        frozen.verify_frozen_integrity().expect("integrity ok");

        // Forking creates revision 2 with parent_study_digest pointing to revision 1.
        let forked = frozen
            .fork_revision("2026-12-15T12:05:00Z", |d| {
                d.decision_rules.min_gain_threshold = 0.03;
            })
            .expect("fork revision");
        assert_eq!(forked.draft.revision, 2);
        assert_eq!(
            forked.draft.parent_study_digest.as_deref(),
            Some(frozen.study_digest.as_str())
        );
        assert_ne!(forked.study_digest, frozen.study_digest);
    }

    #[test]
    fn t_b2_03_neg_rejects_post_freeze_metric_candidate_or_hard_task_tampering() {
        let frozen = sample_study_draft()
            .freeze("2026-12-15T12:01:00Z", None, None)
            .expect("freeze");

        // 1. Changing metrics after freeze rejected.
        let mut mutated_metric = frozen.clone();
        mutated_metric.draft.decision_rules.primary_metric = "row_weighted_delta".to_owned();
        assert!(mutated_metric.verify_frozen_integrity().is_err());

        // 2. Swapping candidate after freeze rejected.
        let mut swapped_cand = frozen.clone();
        swapped_cand.draft.candidate.model_id = "different-model".to_owned();
        assert!(swapped_cand.verify_frozen_integrity().is_err());

        // 3. Dropping hard task after freeze rejected.
        let mut dropped_hard = frozen.clone();
        dropped_hard.draft.projects.retain(|p| p.project_id != "proj-b");
        assert!(dropped_hard.verify_frozen_integrity().is_err());

        // 4. Truncating expected_trials directly rejected.
        let mut truncated_trials = frozen.clone();
        truncated_trials.expected_trials.pop();
        assert!(truncated_trials.verify_frozen_integrity().is_err());

        // 5. Re-frozen tampered copy still rejected by assert_matches_frozen against original.
        let mut refrozen_draft = frozen.draft.clone();
        refrozen_draft.projects.retain(|p| p.project_id != "proj-b");
        let refrozen = refrozen_draft
            .freeze("2026-12-15T12:02:00Z", None, None)
            .expect("refreeze");
        assert!(frozen.assert_matches_frozen(&refrozen).is_err());
    }
}
