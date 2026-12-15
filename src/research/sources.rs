//! B2.02 Sources & Hypotheses registry with append-only revision history, verbatim anchors,
//! author-vs-local claim separation, falsification enforcement, and renamed-duplicate detection.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use chrono::DateTime;
use serde::{Deserialize, Serialize};

use crate::research::{ResearchError, ResearchErrorCode, canonical_serialize_sha256, is_lower_hex_64, sha256_hex};

/// Permitted usage scope of an ingested research source (paper, repo, model card, dataset card).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceScope {
    ReferenceOnly,
    CalibrationAllowed,
    DevAllowed,
    TrainAllowed,
    Restricted,
}

/// Verbatim excerpt anchor inside a versioned source document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceAnchor {
    pub locator: String,
    pub verbatim_quote: String,
    pub anchor_sha256: String,
}

impl SourceAnchor {
    /// Construct a verified verbatim anchor with its SHA-256 digest.
    pub fn new(locator: impl Into<String>, verbatim_quote: impl Into<String>) -> Result<Self> {
        let locator = locator.into();
        let verbatim_quote = verbatim_quote.into();
        if locator.trim().is_empty() || verbatim_quote.trim().is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "source anchor requires non-empty locator and verbatim_quote",
            )
            .into());
        }
        let anchor_sha256 = sha256_hex(verbatim_quote.as_bytes());
        Ok(Self {
            locator,
            verbatim_quote,
            anchor_sha256,
        })
    }

    /// Re-verify that `anchor_sha256` matches the verbatim excerpt bytes.
    pub fn verify(&self) -> Result<()> {
        if self.locator.trim().is_empty() || self.verbatim_quote.trim().is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "source anchor locator and verbatim_quote must be non-empty",
            )
            .into());
        }
        let expected = sha256_hex(self.verbatim_quote.as_bytes());
        if self.anchor_sha256 != expected {
            return Err(
                ResearchError::new(ResearchErrorCode::ContractChainInvalid, "source anchor digest mismatch")
                    .with_field("anchor_sha256")
                    .with_mismatch(expected, self.anchor_sha256.clone())
                    .into(),
            );
        }
        Ok(())
    }
}

/// Append-only revision record preserving superseded source versions and errata lineage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRevisionEntry {
    pub version: String,
    pub previous_digest: String,
    pub new_digest: String,
    pub reason: String,
    pub recorded_at: String,
}

/// Versioned research source snapshot with license, scope, verbatim anchors, and append-only history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRecord {
    pub source_id: String,
    pub tenant: String,
    pub version: String,
    pub uri_or_ref: String,
    pub license: String,
    pub scope: SourceScope,
    pub anchors: Vec<SourceAnchor>,
    pub content_digest: String,
    pub created_at: String,
    #[serde(default)]
    pub revisions: Vec<SourceRevisionEntry>,
}

impl SourceRecord {
    /// Build a validated `SourceRecord` and compute its canonical SHA-256 content digest.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        source_id: impl Into<String>,
        tenant: impl Into<String>,
        version: impl Into<String>,
        uri_or_ref: impl Into<String>,
        license: impl Into<String>,
        scope: SourceScope,
        anchors: Vec<SourceAnchor>,
        created_at: impl Into<String>,
    ) -> Result<Self> {
        let mut record = Self {
            source_id: source_id.into(),
            tenant: tenant.into(),
            version: version.into(),
            uri_or_ref: uri_or_ref.into(),
            license: license.into(),
            scope,
            anchors,
            content_digest: String::new(),
            created_at: created_at.into(),
            revisions: Vec::new(),
        };
        record.content_digest = record.compute_content_digest()?;
        record.validate()?;
        Ok(record)
    }

    /// Compute canonical SHA-256 digest over the immutable source metadata + anchors.
    pub fn compute_content_digest(&self) -> Result<String> {
        #[derive(Serialize)]
        struct CanonicalSource<'a> {
            tenant: &'a str,
            source_id: &'a str,
            version: &'a str,
            uri_or_ref: &'a str,
            license: &'a str,
            scope: SourceScope,
            anchors: &'a [SourceAnchor],
        }
        canonical_serialize_sha256(&CanonicalSource {
            tenant: &self.tenant,
            source_id: &self.source_id,
            version: &self.version,
            uri_or_ref: &self.uri_or_ref,
            license: &self.license,
            scope: self.scope,
            anchors: &self.anchors,
        })
    }

    /// Validate structural fields, RFC-3339 timestamp, verbatim anchor digests, and content digest.
    pub fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("source_id", self.source_id.as_str()),
            ("tenant", self.tenant.as_str()),
            ("version", self.version.as_str()),
            ("uri_or_ref", self.uri_or_ref.as_str()),
            ("license", self.license.as_str()),
        ] {
            if value.trim().is_empty() {
                return Err(ResearchError::new(
                    ResearchErrorCode::SchemaInvalid,
                    format!("source field `{name}` must not be empty"),
                )
                .with_field(name)
                .into());
            }
        }
        DateTime::parse_from_rfc3339(&self.created_at).map_err(|err| {
            ResearchError::new(ResearchErrorCode::SchemaInvalid, format!("invalid created_at: {err}"))
        })?;
        if self.anchors.is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "source record requires at least one verbatim anchor",
            )
            .with_field("anchors")
            .into());
        }
        for anchor in &self.anchors {
            anchor.verify()?;
        }
        let expected = self.compute_content_digest()?;
        if self.content_digest != expected {
            return Err(ResearchError::new(
                ResearchErrorCode::ContractChainInvalid,
                "source content_digest mismatch",
            )
            .with_field("content_digest")
            .with_mismatch(expected, self.content_digest.clone())
            .into());
        }
        Ok(())
    }

    /// Append a new source revision (errata or updated version), keeping full prior revision history.
    pub fn append_revision(
        &self,
        new_version: impl Into<String>,
        new_anchors: Vec<SourceAnchor>,
        reason: impl Into<String>,
        recorded_at: impl Into<String>,
    ) -> Result<Self> {
        let new_version = new_version.into();
        let reason = reason.into();
        let recorded_at = recorded_at.into();
        if new_version.trim().is_empty() || new_version == self.version {
            bail!("appended source revision must specify a distinct non-empty version");
        }
        if reason.trim().is_empty() {
            bail!("source revision requires non-empty reason");
        }
        DateTime::parse_from_rfc3339(&recorded_at)
            .map_err(|err| anyhow::anyhow!("invalid recorded_at timestamp: {err}"))?;
        let mut next = self.clone();
        next.version = new_version.clone();
        next.anchors = new_anchors;
        let new_digest = next.compute_content_digest()?;
        next.content_digest = new_digest.clone();
        next.revisions.push(SourceRevisionEntry {
            version: new_version,
            previous_digest: self.content_digest.clone(),
            new_digest,
            reason,
            recorded_at,
        });
        next.validate()?;
        Ok(next)
    }
}

/// Append-only source catalog indexed by `(tenant, content_digest)`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SourceCatalog {
    records_by_digest: BTreeMap<String, SourceRecord>,
    history_by_source_id: BTreeMap<String, Vec<String>>,
}

impl SourceCatalog {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a new source snapshot or revision without overwriting previous versions.
    pub fn register(&mut self, record: SourceRecord) -> Result<String> {
        record.validate()?;
        let digest = record.content_digest.clone();
        if let Some(existing) = self.records_by_digest.get(&digest) {
            if existing == &record {
                return Ok(digest);
            }
            return Err(ResearchError::new(
                ResearchErrorCode::IdempotencyConflict,
                "conflicting source record for existing content_digest",
            )
            .into());
        }
        self.history_by_source_id
            .entry(record.source_id.clone())
            .or_default()
            .push(digest.clone());
        self.records_by_digest.insert(digest.clone(), record);
        Ok(digest)
    }

    #[must_use]
    pub fn get_by_digest(&self, digest: &str) -> Option<&SourceRecord> {
        self.records_by_digest.get(digest)
    }

    #[must_use]
    pub fn versions_of(&self, source_id: &str) -> Vec<&SourceRecord> {
        self.history_by_source_id
            .get(source_id)
            .map(|digests| digests.iter().filter_map(|d| self.records_by_digest.get(d)).collect())
            .unwrap_or_default()
    }
}

/// Separates claims made by external paper/model authors from locally measured experimental results.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimOrigin {
    AuthorClaim,
    LocalMeasuredResult,
}

/// Structured falsification criterion that can refute a hypothesis.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FalsificationCriterion {
    pub metric: String,
    pub direction: String,
    pub threshold: String,
    pub disconfirming_observation: String,
}

/// Stopping condition bounding exploratory or confirmatory work.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoppingCondition {
    pub kind: String,
    pub limit_description: String,
}

/// Minimal controlled experiment design linked directly to a hypothesis.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MinimalExperimentSpec {
    pub control_arm: String,
    pub treatment_arm: String,
    pub single_changed_factor: String,
    pub expected_observable: String,
}

/// Structured scientific hypothesis traceable to anchored sources and falsifiable experiments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HypothesisRecord {
    pub hypothesis_id: String,
    pub tenant: String,
    pub title: String,
    pub claim_origin: ClaimOrigin,
    pub source_digests: Vec<String>,
    pub research_question: String,
    pub competing_explanations: Vec<String>,
    pub falsification_criteria: Vec<FalsificationCriterion>,
    pub stopping_conditions: Vec<StoppingCondition>,
    pub minimal_experiment: MinimalExperimentSpec,
    pub canonical_content_digest: String,
    pub created_at: String,
}

impl HypothesisRecord {
    /// Build a `HypothesisRecord` and compute its rename-invariant `canonical_content_digest`.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        hypothesis_id: impl Into<String>,
        tenant: impl Into<String>,
        title: impl Into<String>,
        claim_origin: ClaimOrigin,
        source_digests: Vec<String>,
        research_question: impl Into<String>,
        competing_explanations: Vec<String>,
        falsification_criteria: Vec<FalsificationCriterion>,
        stopping_conditions: Vec<StoppingCondition>,
        minimal_experiment: MinimalExperimentSpec,
        created_at: impl Into<String>,
    ) -> Result<Self> {
        let mut record = Self {
            hypothesis_id: hypothesis_id.into(),
            tenant: tenant.into(),
            title: title.into(),
            claim_origin,
            source_digests,
            research_question: research_question.into(),
            competing_explanations,
            falsification_criteria,
            stopping_conditions,
            minimal_experiment,
            canonical_content_digest: String::new(),
            created_at: created_at.into(),
        };
        record.canonical_content_digest = record.compute_canonical_content_digest()?;
        record.validate_shape()?;
        Ok(record)
    }

    /// Compute canonical digest over semantic content (normalized whitespace/case, sorted sets),
    /// deliberately excluding `hypothesis_id` and `title` so renamed duplicates collide cleanly.
    pub fn compute_canonical_content_digest(&self) -> Result<String> {
        let norm = |s: &str| -> String { s.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase() };
        let mut sources: Vec<String> = self
            .source_digests
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .collect();
        sources.sort();
        sources.dedup();
        let mut competing: Vec<String> = self.competing_explanations.iter().map(|s| norm(s)).collect();
        competing.sort();
        competing.dedup();
        let mut falsification: Vec<(String, String, String, String)> = self
            .falsification_criteria
            .iter()
            .map(|c| {
                (
                    norm(&c.metric),
                    norm(&c.direction),
                    norm(&c.threshold),
                    norm(&c.disconfirming_observation),
                )
            })
            .collect();
        falsification.sort();
        let mut stopping: Vec<(String, String)> = self
            .stopping_conditions
            .iter()
            .map(|s| (norm(&s.kind), norm(&s.limit_description)))
            .collect();
        stopping.sort();

        #[derive(Serialize)]
        struct SemanticHypothesis {
            tenant: String,
            source_digests: Vec<String>,
            research_question: String,
            competing_explanations: Vec<String>,
            falsification_criteria: Vec<(String, String, String, String)>,
            stopping_conditions: Vec<(String, String)>,
            control_arm: String,
            treatment_arm: String,
            single_changed_factor: String,
            expected_observable: String,
        }

        canonical_serialize_sha256(&SemanticHypothesis {
            tenant: norm(&self.tenant),
            source_digests: sources,
            research_question: norm(&self.research_question),
            competing_explanations: competing,
            falsification_criteria: falsification,
            stopping_conditions: stopping,
            control_arm: norm(&self.minimal_experiment.control_arm),
            treatment_arm: norm(&self.minimal_experiment.treatment_arm),
            single_changed_factor: norm(&self.minimal_experiment.single_changed_factor),
            expected_observable: norm(&self.minimal_experiment.expected_observable),
        })
    }

    /// Validate structural shape (timestamp, minimal experiment, digest match).
    pub fn validate_shape(&self) -> Result<()> {
        if self.hypothesis_id.trim().is_empty()
            || self.tenant.trim().is_empty()
            || self.title.trim().is_empty()
            || self.research_question.trim().is_empty()
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "hypothesis requires non-empty id, tenant, title, and research_question",
            )
            .into());
        }
        DateTime::parse_from_rfc3339(&self.created_at).map_err(|err| {
            ResearchError::new(ResearchErrorCode::SchemaInvalid, format!("invalid created_at: {err}"))
        })?;
        if self.minimal_experiment.control_arm.trim().is_empty()
            || self.minimal_experiment.treatment_arm.trim().is_empty()
            || self.minimal_experiment.single_changed_factor.trim().is_empty()
            || self.minimal_experiment.expected_observable.trim().is_empty()
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "minimal_experiment requires control_arm, treatment_arm, single_changed_factor, and expected_observable",
            )
            .into());
        }
        if self.minimal_experiment.control_arm.trim() == self.minimal_experiment.treatment_arm.trim() {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "minimal_experiment control_arm and treatment_arm must be distinct",
            )
            .into());
        }
        let expected_digest = self.compute_canonical_content_digest()?;
        if self.canonical_content_digest != expected_digest {
            return Err(ResearchError::new(
                ResearchErrorCode::ContractChainInvalid,
                "hypothesis canonical_content_digest mismatch",
            )
            .with_mismatch(expected_digest, self.canonical_content_digest.clone())
            .into());
        }
        Ok(())
    }

    /// Enforce B2.02 admission gate before a hypothesis may advance to a confirmatory study.
    pub fn validate_for_confirmation(&self, catalog: &SourceCatalog) -> Result<()> {
        self.validate_shape()?;
        if self.source_digests.is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "cannot advance to confirmation without at least one anchored source",
            )
            .with_field("source_digests")
            .into());
        }
        let mut verified_anchor_count = 0usize;
        for digest in &self.source_digests {
            if !is_lower_hex_64(digest) {
                return Err(ResearchError::new(
                    ResearchErrorCode::SchemaInvalid,
                    format!("invalid source digest `{digest}`"),
                )
                .with_field("source_digests")
                .into());
            }
            let source = catalog.get_by_digest(digest).ok_or_else(|| {
                ResearchError::new(
                    ResearchErrorCode::ParentDependency,
                    format!("referenced source digest `{digest}` is not registered in SourceCatalog"),
                )
            })?;
            source.validate()?;
            if source.tenant != self.tenant {
                return Err(ResearchError::new(
                    ResearchErrorCode::UnauthorizedGrant,
                    "source tenant does not match hypothesis tenant",
                )
                .into());
            }
            if source.scope == SourceScope::Restricted {
                return Err(ResearchError::new(
                    ResearchErrorCode::UnauthorizedGrant,
                    format!(
                        "source `{}` is restricted and cannot back confirmation",
                        source.source_id
                    ),
                )
                .into());
            }
            verified_anchor_count = verified_anchor_count.saturating_add(source.anchors.len());
        }
        if verified_anchor_count == 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "referenced sources carry zero verbatim anchors",
            )
            .into());
        }
        if self.competing_explanations.is_empty()
            || self.competing_explanations.iter().any(|item| item.trim().is_empty())
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "confirmation requires at least one non-empty competing explanation",
            )
            .with_field("competing_explanations")
            .into());
        }
        if self.falsification_criteria.is_empty()
            || self.falsification_criteria.iter().any(|c| {
                c.metric.trim().is_empty()
                    || c.direction.trim().is_empty()
                    || c.threshold.trim().is_empty()
                    || c.disconfirming_observation.trim().is_empty()
            })
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "confirmation requires explicit falsification criteria",
            )
            .with_field("falsification_criteria")
            .into());
        }
        if self.stopping_conditions.is_empty()
            || self
                .stopping_conditions
                .iter()
                .any(|s| s.kind.trim().is_empty() || s.limit_description.trim().is_empty())
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "confirmation requires explicit stopping conditions",
            )
            .with_field("stopping_conditions")
            .into());
        }
        Ok(())
    }
}

/// Hypothesis registry preventing renamed-duplicate hypotheses and checking source lineage.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HypothesisRegistry {
    by_content_digest: BTreeMap<String, HypothesisRecord>,
    seen_ids: BTreeSet<String>,
}

impl HypothesisRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a hypothesis after checking source anchors, falsification criteria, and duplicate
    /// canonical content digest (rejects renamed duplicates!).
    pub fn register_for_confirmation(
        &mut self,
        hypothesis: HypothesisRecord,
        catalog: &SourceCatalog,
    ) -> Result<String> {
        hypothesis.validate_for_confirmation(catalog)?;
        if let Some(existing) = self.by_content_digest.get(&hypothesis.canonical_content_digest) {
            return Err(ResearchError::new(
                ResearchErrorCode::DuplicateHypothesis,
                format!(
                    "duplicate hypothesis content (matches existing `{}` / `{}`)",
                    existing.hypothesis_id, existing.title
                ),
            )
            .with_field("canonical_content_digest")
            .into());
        }
        if !self.seen_ids.insert(hypothesis.hypothesis_id.clone()) {
            return Err(ResearchError::new(
                ResearchErrorCode::IdempotencyConflict,
                format!("hypothesis_id `{}` is already registered", hypothesis.hypothesis_id),
            )
            .into());
        }
        let digest = hypothesis.canonical_content_digest.clone();
        self.by_content_digest.insert(digest.clone(), hypothesis);
        Ok(digest)
    }

    #[must_use]
    pub fn get_by_digest(&self, digest: &str) -> Option<&HypothesisRecord> {
        self.by_content_digest.get(digest)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn sample_source() -> SourceRecord {
        let anchor = SourceAnchor::new(
            "Section 4.2, Table 3",
            "Pruning inactive MoE experts preserves 99.1% pass@1 on dev when shared experts stay frozen.",
        )
        .expect("anchor");
        SourceRecord::build(
            "paper-moe-2026",
            "tenant-alpha",
            "v1",
            "https://example.org/papers/moe-2026-v1",
            "CC-BY-4.0",
            SourceScope::DevAllowed,
            vec![anchor],
            "2026-12-15T10:00:00Z",
        )
        .expect("source")
    }

    fn sample_hypothesis(id: &str, title: &str, source_digests: Vec<String>) -> HypothesisRecord {
        HypothesisRecord::build(
            id,
            "tenant-alpha",
            title,
            ClaimOrigin::AuthorClaim,
            source_digests,
            "Does pruning inactive experts while freezing shared layers keep dev pass@1 within 1pp?",
            vec![
                "Gain/retention comes from lower KV pressure rather than expert specialization".to_owned(),
                "Random same-size expert removal matches evidence-guided selection".to_owned(),
            ],
            vec![FalsificationCriterion {
                metric: "project_equal_weight_delta".to_owned(),
                direction: "lower_bound_lt".to_owned(),
                threshold: "-0.01".to_owned(),
                disconfirming_observation: "95% CI lower bound drops below -1pp on dev projects".to_owned(),
            }],
            vec![StoppingCondition {
                kind: "budget_or_rounds".to_owned(),
                limit_description: "Stop after 3 dev rounds or 0 paid budget limit".to_owned(),
            }],
            MinimalExperimentSpec {
                control_arm: "parent-dense-qwen4".to_owned(),
                treatment_arm: "pruned-sparse-qwen4-k2".to_owned(),
                single_changed_factor: "inactive_expert_pruning".to_owned(),
                expected_observable: "paired project-equal-weight pass@1 delta and latency".to_owned(),
            },
            "2026-12-15T10:05:00Z",
        )
        .expect("hypothesis")
    }

    #[test]
    fn t_b2_02_pos_source_revision_lineage_traces_to_controlled_hypothesis() {
        let mut catalog = SourceCatalog::new();
        let src_v1 = sample_source();
        let d1 = catalog.register(src_v1.clone()).expect("register v1");
        let errata_anchor = SourceAnchor::new(
            "Errata 2026-12-15",
            "Table 3 denominator corrected from 200 to 195 tasks.",
        )
        .expect("errata anchor");
        let src_v2 = src_v1
            .append_revision(
                "v2",
                vec![src_v1.anchors[0].clone(), errata_anchor],
                "table denominator errata",
                "2026-12-15T11:00:00Z",
            )
            .expect("append revision");
        let d2 = catalog.register(src_v2).expect("register v2");
        assert_ne!(d1, d2);
        assert_eq!(catalog.versions_of("paper-moe-2026").len(), 2);

        let mut registry = HypothesisRegistry::new();
        let hyp = sample_hypothesis("hyp-001", "MoE pruning retention", vec![d2]);
        let hyp_digest = registry
            .register_for_confirmation(hyp, &catalog)
            .expect("admit valid hypothesis");
        assert!(is_lower_hex_64(&hyp_digest));
        assert!(registry.get_by_digest(&hyp_digest).is_some());
    }

    #[test]
    fn t_b2_02_neg_rejects_unanchored_missing_falsification_and_renamed_duplicates() {
        let mut catalog = SourceCatalog::new();
        let src = sample_source();
        let src_digest = catalog.register(src).expect("register");
        let mut registry = HypothesisRegistry::new();

        // 1. Unanchored / sourceless author claim rejected.
        let sourceless = sample_hypothesis("hyp-no-src", "Sourceless claim", vec![]);
        assert!(registry.register_for_confirmation(sourceless, &catalog).is_err());

        // 2. Unregistered source digest rejected.
        let unknown_src = sample_hypothesis("hyp-bad-src", "Unknown source", vec!["a".repeat(64)]);
        assert!(registry.register_for_confirmation(unknown_src, &catalog).is_err());

        // 3. Missing falsification criteria rejected.
        let mut no_falsif = sample_hypothesis("hyp-no-falsif", "Unfalsifiable", vec![src_digest.clone()]);
        no_falsif.falsification_criteria.clear();
        no_falsif.canonical_content_digest = no_falsif.compute_canonical_content_digest().expect("recompute");
        assert!(registry.register_for_confirmation(no_falsif, &catalog).is_err());

        // 4. Renamed duplicate hypothesis with identical canonical content rejected!
        let first = sample_hypothesis("hyp-orig", "Original Name", vec![src_digest.clone()]);
        registry
            .register_for_confirmation(first, &catalog)
            .expect("register first");
        let renamed_dup = sample_hypothesis("hyp-renamed-2", "Completely Different Title", vec![src_digest]);
        let err = registry
            .register_for_confirmation(renamed_dup, &catalog)
            .expect_err("renamed duplicate must be rejected");
        assert!(err.to_string().contains("DUPLICATE_HYPOTHESIS"));
    }
}
