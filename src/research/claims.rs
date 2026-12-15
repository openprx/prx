//! B2.08 Evidence-Linked Claim Ledger and Transitive Revocation Propagation.
//!
//! Every numerical claim recorded in [`ClaimLedger`] MUST carry verified citations linking back
//! to `(receipt_digest, raw_rows_digest, aggregator_version, denominator, ci_95)`.
//! Revoking a source, artifact, study, review, or claim transitively propagates `REVOKED`
//! to all dependent claims, reports, and release eligibility while preserving the full audit trail.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::research::analysis::{ResearchConclusion, ReviewArtifact};
use crate::research::{ResearchError, ResearchErrorCode, canonical_serialize_sha256, is_lower_hex_64};

/// Verifiable numeric citation anchoring a figure in a report or claim to immutable raw evidence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricCitation {
    pub label: String,
    pub value: f64,
    pub unit: String,
    pub receipt_digest: String,
    pub raw_rows_digest: String,
    pub aggregator_version: String,
    pub denominator: usize,
    pub ci_95_low: f64,
    pub ci_95_high: f64,
}

impl MetricCitation {
    /// Validate basic structural invariants (non-zero denominator, finite values, valid digests).
    pub fn validate_shape(&self) -> Result<()> {
        if self.label.trim().is_empty() || self.unit.trim().is_empty() || self.aggregator_version.trim().is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::FigureUnlinked,
                "metric citation requires non-empty label, unit, and aggregator_version",
            )
            .into());
        }
        if self.denominator == 0 {
            return Err(ResearchError::new(
                ResearchErrorCode::FigureUnlinked,
                format!("metric citation `{}` has zero denominator", self.label),
            )
            .with_field("denominator")
            .into());
        }
        if !self.value.is_finite()
            || !self.ci_95_low.is_finite()
            || !self.ci_95_high.is_finite()
            || self.ci_95_low > self.ci_95_high
        {
            return Err(ResearchError::new(
                ResearchErrorCode::FigureUnlinked,
                format!("metric citation `{}` has invalid or non-finite value/CI", self.label),
            )
            .into());
        }
        if !is_lower_hex_64(&self.receipt_digest) || !is_lower_hex_64(&self.raw_rows_digest) {
            return Err(ResearchError::new(
                ResearchErrorCode::FigureUnlinked,
                format!(
                    "metric citation `{}` must link to valid 64-hex receipt_digest and raw_rows_digest",
                    self.label
                ),
            )
            .into());
        }
        Ok(())
    }

    /// Verify that this citation matches a figure actually produced by `review`.
    pub fn verify_against_review(&self, review: &ReviewArtifact) -> Result<()> {
        self.validate_shape()?;
        if self.aggregator_version != review.aggregator_version {
            return Err(ResearchError::new(
                ResearchErrorCode::FigureUnlinked,
                "citation aggregator_version does not match review artifact",
            )
            .with_mismatch(review.aggregator_version.clone(), self.aggregator_version.clone())
            .into());
        }
        if self.raw_rows_digest != review.raw_rows_bundle_digest {
            return Err(ResearchError::new(
                ResearchErrorCode::FigureUnlinked,
                "citation raw_rows_digest does not match review raw_rows_bundle_digest",
            )
            .with_mismatch(review.raw_rows_bundle_digest.clone(), self.raw_rows_digest.clone())
            .into());
        }
        let receipt_matches = self.receipt_digest == review.review_digest
            || review.receipt_digests.iter().any(|d| d == &self.receipt_digest);
        if !receipt_matches {
            return Err(ResearchError::new(
                ResearchErrorCode::FigureUnlinked,
                "citation receipt_digest is not part of the verified review artifact",
            )
            .into());
        }

        // Cross-check numeric value, denominator, and 95% CI against named review estimands.
        let matched_estimand = [&review.project_equal_weight, &review.row_weighted]
            .into_iter()
            .find(|est| est.estimand_name == self.label);
        if let Some(est) = matched_estimand {
            let tol = 1e-9;
            if self.denominator != est.denominator
                || (self.value - est.point_estimate).abs() > tol
                || (self.ci_95_low - est.ci_95_low).abs() > tol
                || (self.ci_95_high - est.ci_95_high).abs() > tol
            {
                return Err(ResearchError::new(
                    ResearchErrorCode::FigureUnlinked,
                    format!("fabricated or altered numeric figure detected for `{}`", self.label),
                )
                .with_mismatch(
                    format!("{:.6} (n={})", est.point_estimate, est.denominator),
                    format!("{:.6} (n={})", self.value, self.denominator),
                )
                .into());
            }
        } else {
            return Err(ResearchError::new(
                ResearchErrorCode::FigureUnlinked,
                format!("unknown/unverified metric label `{}` not backed by review", self.label),
            )
            .into());
        }
        Ok(())
    }
}

/// Auditable claim record covering positive, negative, inconclusive, invalid, blocked, and revoked outcomes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimRecord {
    pub claim_id: String,
    pub claim_digest: String,
    pub study_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_digest: Option<String>,
    pub status: ResearchConclusion,
    pub statement: String,
    pub citations: Vec<MetricCitation>,
    pub source_digests: Vec<String>,
    pub artifact_digests: Vec<String>,
    pub counterexamples: Vec<String>,
    pub scope_limits: Vec<String>,
    pub reviewer_id: String,
    pub release_eligible: bool,
    pub created_at: String,
}

impl ClaimRecord {
    /// Build a claim record and compute its canonical `claim_digest`.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        claim_id: impl Into<String>,
        study_digest: impl Into<String>,
        review_digest: Option<String>,
        status: ResearchConclusion,
        statement: impl Into<String>,
        citations: Vec<MetricCitation>,
        source_digests: Vec<String>,
        artifact_digests: Vec<String>,
        counterexamples: Vec<String>,
        scope_limits: Vec<String>,
        reviewer_id: impl Into<String>,
        created_at: impl Into<String>,
    ) -> Result<Self> {
        let release_eligible = status == ResearchConclusion::Supported && !citations.is_empty();
        let mut record = Self {
            claim_id: claim_id.into(),
            claim_digest: String::new(),
            study_digest: study_digest.into(),
            review_digest,
            status,
            statement: statement.into(),
            citations,
            source_digests,
            artifact_digests,
            counterexamples,
            scope_limits,
            reviewer_id: reviewer_id.into(),
            release_eligible,
            created_at: created_at.into(),
        };
        record.claim_digest = record.compute_digest()?;
        Ok(record)
    }

    /// Compute canonical SHA-256 over the immutable claim fields.
    pub fn compute_digest(&self) -> Result<String> {
        #[derive(Serialize)]
        struct Body<'a> {
            claim_id: &'a str,
            study_digest: &'a str,
            review_digest: Option<&'a str>,
            statement: &'a str,
            citations: &'a [MetricCitation],
            source_digests: &'a [String],
            artifact_digests: &'a [String],
            counterexamples: &'a [String],
            scope_limits: &'a [String],
            reviewer_id: &'a str,
            created_at: &'a str,
        }
        canonical_serialize_sha256(&Body {
            claim_id: &self.claim_id,
            study_digest: &self.study_digest,
            review_digest: self.review_digest.as_deref(),
            statement: &self.statement,
            citations: &self.citations,
            source_digests: &self.source_digests,
            artifact_digests: &self.artifact_digests,
            counterexamples: &self.counterexamples,
            scope_limits: &self.scope_limits,
            reviewer_id: &self.reviewer_id,
            created_at: &self.created_at,
        })
    }
}

/// Report reference tracked by the claim ledger so revocations propagate into published reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependentReportRecord {
    pub report_id: String,
    pub report_digest: String,
    pub claim_digests: Vec<String>,
    pub status: ResearchConclusion,
    pub release_eligible: bool,
}

/// Immutable revocation audit record preserved in the ledger history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevocationAuditEntry {
    pub revocation_id: String,
    pub target_digest: String,
    pub reason: String,
    pub actor: String,
    pub revoked_at: String,
    pub affected_claim_digests: Vec<String>,
    pub affected_report_digests: Vec<String>,
}

/// Durable claim and revocation dependency ledger.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimLedger {
    pub schema: String,
    pub claims: BTreeMap<String, ClaimRecord>,
    pub reports: BTreeMap<String, DependentReportRecord>,
    pub revoked_targets: BTreeSet<String>,
    pub revocation_audit: Vec<RevocationAuditEntry>,
}

impl ClaimLedger {
    #[must_use]
    pub fn new() -> Self {
        Self {
            schema: "prx-research/claim-ledger/v1".to_owned(),
            claims: BTreeMap::new(),
            reports: BTreeMap::new(),
            revoked_targets: BTreeSet::new(),
            revocation_audit: Vec::new(),
        }
    }

    /// Record a claim after checking citation backing against an optional verified [`ReviewArtifact`].
    ///
    /// - `Supported` / `Refuted` / `Inconclusive` claims MUST provide verified citations backed by `review`.
    /// - `Invalid` / `Blocked` / `Revoked` records are explicitly allowed even without completed paired
    ///   statistics so negative/blocked audit records are always preserved.
    pub fn record_claim(&mut self, mut claim: ClaimRecord, review: Option<&ReviewArtifact>) -> Result<String> {
        if claim.claim_id.trim().is_empty() || claim.statement.trim().is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "claim requires non-empty claim_id and statement",
            )
            .into());
        }
        if matches!(
            claim.status,
            ResearchConclusion::Supported | ResearchConclusion::Refuted | ResearchConclusion::Inconclusive
        ) {
            let rev = review.ok_or_else(|| {
                ResearchError::new(
                    ResearchErrorCode::FigureUnlinked,
                    "empirical claim requires a verified ReviewArtifact",
                )
            })?;
            rev.verify_integrity()?;
            if claim.citations.is_empty() {
                return Err(ResearchError::new(
                    ResearchErrorCode::FigureUnlinked,
                    "empirical claim requires at least one verified MetricCitation",
                )
                .into());
            }
            for cit in &claim.citations {
                cit.verify_against_review(rev)?;
            }
        } else {
            // Even on Invalid/Blocked/Revoked, any supplied citation must still be structurally valid.
            for cit in &claim.citations {
                cit.validate_shape()?;
            }
            claim.release_eligible = false;
        }

        // If any referenced source, artifact, study, or review is already revoked, mark REVOKED immediately.
        if self.depends_on_revoked(&claim) {
            claim.status = ResearchConclusion::Revoked;
            claim.release_eligible = false;
        }
        let digest = claim.claim_digest.clone();
        self.claims.insert(digest.clone(), claim);
        Ok(digest)
    }

    /// Register a generated report and link it to its backing claims for revocation propagation.
    pub fn register_report(&mut self, mut report: DependentReportRecord) -> Result<()> {
        if report.report_id.trim().is_empty() || !is_lower_hex_64(&report.report_digest) {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "report record requires non-empty report_id and 64-hex report_digest",
            )
            .into());
        }
        let any_revoked = report.claim_digests.iter().any(|cd| {
            self.revoked_targets.contains(cd)
                || self
                    .claims
                    .get(cd)
                    .is_some_and(|c| c.status == ResearchConclusion::Revoked)
        });
        if any_revoked {
            report.status = ResearchConclusion::Revoked;
            report.release_eligible = false;
        }
        self.reports.insert(report.report_digest.clone(), report);
        Ok(())
    }

    /// Revoke any source, artifact, study, review, or claim digest and transitively propagate
    /// `REVOKED` + `release_eligible = false` to all dependent claims and reports while appending
    /// an immutable audit entry.
    pub fn revoke(
        &mut self,
        target_digest: impl Into<String>,
        reason: impl Into<String>,
        actor: impl Into<String>,
        revoked_at: impl Into<String>,
    ) -> Result<RevocationAuditEntry> {
        let target_digest = target_digest.into();
        let reason = reason.into();
        let actor = actor.into();
        let revoked_at = revoked_at.into();
        if !is_lower_hex_64(&target_digest) {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "revocation target_digest must be 64-char lowercase hex",
            )
            .into());
        }
        if reason.trim().is_empty() || actor.trim().is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "revocation requires non-empty reason and actor",
            )
            .into());
        }

        self.revoked_targets.insert(target_digest.clone());
        let mut affected_claims = BTreeSet::new();

        // Fixed-point transitive propagation across claim dependencies.
        loop {
            let mut newly_revoked = Vec::new();
            for (digest, claim) in &self.claims {
                if !affected_claims.contains(digest) && self.depends_on_revoked(claim) {
                    newly_revoked.push(digest.clone());
                }
            }
            if newly_revoked.is_empty() {
                break;
            }
            for cd in newly_revoked {
                if let Some(claim) = self.claims.get_mut(&cd) {
                    claim.status = ResearchConclusion::Revoked;
                    claim.release_eligible = false;
                }
                self.revoked_targets.insert(cd.clone());
                affected_claims.insert(cd);
            }
        }

        let mut affected_reports = BTreeSet::new();
        for (rd, report) in &mut self.reports {
            let touches_revoked = self.revoked_targets.contains(rd)
                || report
                    .claim_digests
                    .iter()
                    .any(|cd| self.revoked_targets.contains(cd) || affected_claims.contains(cd));
            if touches_revoked {
                report.status = ResearchConclusion::Revoked;
                report.release_eligible = false;
                affected_reports.insert(rd.clone());
            }
        }

        let entry = RevocationAuditEntry {
            revocation_id: format!("rev-{}", uuid::Uuid::new_v4().simple()),
            target_digest,
            reason,
            actor,
            revoked_at,
            affected_claim_digests: affected_claims.into_iter().collect(),
            affected_report_digests: affected_reports.into_iter().collect(),
        };
        self.revocation_audit.push(entry.clone());
        Ok(entry)
    }

    fn depends_on_revoked(&self, claim: &ClaimRecord) -> bool {
        self.revoked_targets.contains(&claim.claim_digest)
            || self.revoked_targets.contains(&claim.study_digest)
            || claim
                .review_digest
                .as_deref()
                .is_some_and(|rd| self.revoked_targets.contains(rd))
            || claim.source_digests.iter().any(|d| self.revoked_targets.contains(d))
            || claim.artifact_digests.iter().any(|d| self.revoked_targets.contains(d))
            || claim.citations.iter().any(|c| {
                self.revoked_targets.contains(&c.receipt_digest) || self.revoked_targets.contains(&c.raw_rows_digest)
            })
    }
}
