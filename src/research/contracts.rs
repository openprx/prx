//! B2.01 Shared Evidence Contracts, Canonical JSON Chain Validation, and B01-B07/B10 Parity.
//!
//! Validates:
//! - The 6-stage canonical JSON SHA-256 contract chain (`component -> handoff -> recipe -> study
//!   -> receipt -> verdict`) matching `contracts/*.schema.json` and `tools/check_contracts.py`.
//! - Production contract envelopes (`schema`, `version`, `tenant`, `producer`, `created_at`,
//!   `content_digest`, plus external non-self-referential signature envelope) while rejecting
//!   `fixture_only` payloads in production admission.
//! - Cross-repo counterexamples B01-B07 and B10:
//!   - B01: `repo_clean=false` -> quarantined (`total=None`, never `1.0`).
//!   - B02: exit 137 / SIGKILL without attributed OOM -> `UnattributedExit137` (`total=None`).
//!   - B03: strict bidirectional `tv-evidence-v1` schema round-trip rejecting unknown fields,
//!     duplicate keys, missing `snapshot_id`, and invalid schema versions.
//!   - B04: exact 1-to-1 join key `(tenant, run_id, root_task, rollout_id, attempt, sample_id,
//!     snapshot_id, split)`.
//!   - B05: `sealed_test` quarantined before writing training JSONL.
//!   - B06: run-isolated `<out_dir>/<run_id>/` publishing a fresh empty manifest (`sample_count=0`)
//!     on all-negative reruns.
//!   - B07: signed full-coverage split registry rejecting any unregistered `root_task` / group.
//!   - B10: rejection of sealed leakage markers and scheduler `skipped` states in evidence admission.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::research::{
    ResearchError, ResearchErrorCode, canonical_json_sha256, canonical_json_string, hmac_sha256_hex, is_lower_hex_64,
    read_json_value_strict, verify_hmac_sha256_hex,
};
use crate::self_system::evolution::tv_contracts::{
    TvEvidenceV1, TvRewardV1, TvSplitKind, TvSplitRegistryEntryV1, evaluate_reward_truth_v2_1,
    validate_split_registry_entries, validate_tv_evidence_v1, verify_split_registry_coverage,
};
pub use crate::self_system::evolution::tv_handoff::{
    SCHEMA_TV_HANDOFF_V1, TvApprovedVariantEntry, TvHandoffKind, TvHandoffManifestV1, TvHandoffValidationReport,
    parse_and_validate_tv_handoff_v1 as verify_unified_tv_handoff_v1, validate_tv_handoff_v1,
};

/// Canonical stage order of the 6-file TV-PRX contract chain.
pub const CONTRACT_CHAIN_NAMES: [&str; 6] = ["component", "handoff", "recipe", "study", "receipt", "verdict"];

const SCHEMA_COMPONENT_V1: &str = "tv-prx-example/component/v1";
const SCHEMA_HANDOFF_V1: &str = "tv-prx-example/handoff/v1";
const SCHEMA_RECIPE_V1: &str = "tv-prx-example/recipe/v1";
const SCHEMA_STUDY_V1: &str = "tv-prx-example/study/v1";
const SCHEMA_RECEIPT_V1: &str = "tv-prx-example/receipt/v1";
const SCHEMA_VERDICT_V1: &str = "tv-prx-example/verdict/v1";
const PURPOSE_FIXTURE_ONLY: &str = "fixture_only";
const MAX_ARRAY_LEN: usize = 500;
const MAX_INT_BOUND: i64 = 1_000_000_000;
const MIN_DELTA_BOUND: i64 = -100_000_000;

/// External signature envelope wrapping an immutable production contract object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalSignatureEnvelope {
    pub algorithm: String,
    pub key_id: String,
    pub signer: String,
    pub signature_hex: String,
}

/// Production-grade object envelope carrying mandatory §3.1 provenance and integrity metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProductionContractEnvelope<T> {
    pub schema: String,
    pub version: String,
    pub tenant: String,
    pub producer: String,
    pub created_at: String,
    pub content_digest: String,
    pub payload: T,
}

/// Signed wrapper separating external signature verification from the inner canonical digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedProductionContract<T> {
    pub envelope: ProductionContractEnvelope<T>,
    pub signature: ExternalSignatureEnvelope,
}

impl<T: Serialize> ProductionContractEnvelope<T> {
    /// Construct a production envelope after checking that `payload` is not marked `fixture_only`.
    pub fn build(
        schema: impl Into<String>,
        version: impl Into<String>,
        tenant: impl Into<String>,
        producer: impl Into<String>,
        created_at: impl Into<String>,
        payload: T,
    ) -> Result<Self> {
        let payload_val = serde_json::to_value(&payload).context("failed converting contract payload to JSON")?;
        reject_fixture_purpose(&payload_val)?;
        let content_digest = canonical_json_sha256(&payload_val)?;
        let envelope = Self {
            schema: schema.into(),
            version: version.into(),
            tenant: tenant.into(),
            producer: producer.into(),
            created_at: created_at.into(),
            content_digest,
            payload,
        };
        envelope.validate()?;
        Ok(envelope)
    }

    /// Validate all mandatory production fields, RFC-3339 timestamp, non-fixture policy, and digest.
    pub fn validate(&self) -> Result<()> {
        if self.schema.trim().is_empty()
            || self.version.trim().is_empty()
            || self.tenant.trim().is_empty()
            || self.producer.trim().is_empty()
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "production envelope requires non-empty schema, version, tenant, and producer",
            )
            .into());
        }
        DateTime::parse_from_rfc3339(&self.created_at).with_context(|| {
            format!(
                "production envelope created_at must be valid RFC-3339, got `{}`",
                self.created_at
            )
        })?;
        let payload_val = serde_json::to_value(&self.payload).context("failed serializing envelope payload")?;
        reject_fixture_purpose(&payload_val)?;
        let expected_digest = canonical_json_sha256(&payload_val)?;
        if self.content_digest != expected_digest {
            return Err(ResearchError::new(
                ResearchErrorCode::ContractChainInvalid,
                "production envelope content_digest mismatch",
            )
            .with_field("content_digest")
            .with_mismatch(expected_digest, self.content_digest.clone())
            .into());
        }
        Ok(())
    }

    /// Sign this production envelope with an external HMAC-SHA256 signature envelope.
    pub fn sign_hmac(
        self,
        key_id: impl Into<String>,
        signer: impl Into<String>,
        key: &[u8],
    ) -> Result<SignedProductionContract<T>> {
        self.validate()?;
        let canonical = canonical_json_string(&serde_json::to_value(&self)?)?;
        let signature_hex = hmac_sha256_hex(key, canonical.as_bytes())?;
        Ok(SignedProductionContract {
            envelope: self,
            signature: ExternalSignatureEnvelope {
                algorithm: "hmac-sha256".to_owned(),
                key_id: key_id.into(),
                signer: signer.into(),
                signature_hex,
            },
        })
    }
}

impl<T: Serialize> SignedProductionContract<T> {
    /// Verify both inner production envelope invariants and the external HMAC-SHA256 signature.
    pub fn verify_hmac(&self, key: &[u8]) -> Result<()> {
        self.envelope.validate()?;
        if self.signature.algorithm != "hmac-sha256" {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                format!("unsupported signature algorithm `{}`", self.signature.algorithm),
            )
            .into());
        }
        if self.signature.key_id.trim().is_empty() || self.signature.signer.trim().is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                "signature envelope requires non-empty key_id and signer",
            )
            .into());
        }
        let canonical = canonical_json_string(&serde_json::to_value(&self.envelope)?)?;
        if !verify_hmac_sha256_hex(key, canonical.as_bytes(), &self.signature.signature_hex)? {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                "external contract signature verification failed",
            )
            .into());
        }
        Ok(())
    }
}

fn reject_fixture_purpose(value: &Value) -> Result<()> {
    if value
        .as_object()
        .and_then(|obj| obj.get("purpose"))
        .and_then(Value::as_str)
        == Some(PURPOSE_FIXTURE_ONLY)
    {
        return Err(ResearchError::new(
            ResearchErrorCode::SchemaInvalid,
            "fixture_only contract payload is forbidden on production admission paths",
        )
        .with_field("purpose")
        .into());
    }
    Ok(())
}

/// Verified summary of a 6-file canonical JSON contract chain (`component -> verdict`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedContractChainSummary {
    pub mode: String,
    pub digests: BTreeMap<String, String>,
    pub paired_delta_numerator: i64,
    pub paired_delta_denominator: i64,
    pub release_allowed: bool,
    pub decision: String,
}

/// Load and validate all 6 contract JSON files (`component.json` .. `verdict.json`) from `dir`.
pub fn verify_contract_chain_dir(dir: &Path) -> Result<VerifiedContractChainSummary> {
    let mut rows = BTreeMap::new();
    for name in CONTRACT_CHAIN_NAMES {
        let path = dir.join(format!("{name}.json"));
        let val = read_json_value_strict(&path)
            .with_context(|| format!("failed reading contract file {}", path.display()))?;
        rows.insert(name.to_owned(), val);
    }
    verify_fixture_contract_chain(&rows)
}

/// Validate the 6-object fixture contract chain with exact rejection code parity against
/// `tools/check_contracts.py` (`CHAIN`, `FIELDS`, `ROUTING`, `PROTECTED`, `INVERSE`, etc.).
pub fn verify_fixture_contract_chain(rows: &BTreeMap<String, Value>) -> Result<VerifiedContractChainSummary> {
    let mut digests: BTreeMap<String, String> = BTreeMap::new();
    for (idx, name) in CONTRACT_CHAIN_NAMES.iter().enumerate() {
        let val = rows
            .get(*name)
            .ok_or_else(|| anyhow::anyhow!("FIELDS: missing contract `{name}`"))?;
        validate_fixture_stage_schema(name, val)?;
        if idx > 0 {
            let prev_name = CONTRACT_CHAIN_NAMES
                .get(idx - 1)
                .ok_or_else(|| anyhow::anyhow!("CHAIN"))?;
            let prev_digest = digests.get(*prev_name).ok_or_else(|| anyhow::anyhow!("CHAIN"))?;
            let claimed = require_str_field(val, "previous_sha256")?;
            if claimed != prev_digest.as_str() {
                bail!("CHAIN");
            }
        }
        digests.insert((*name).to_owned(), canonical_json_sha256(val)?);
    }

    let component = rows.get("component").ok_or_else(|| anyhow::anyhow!("FIELDS"))?;
    let handoff = rows.get("handoff").ok_or_else(|| anyhow::anyhow!("FIELDS"))?;
    let recipe = rows.get("recipe").ok_or_else(|| anyhow::anyhow!("FIELDS"))?;
    let study = rows.get("study").ok_or_else(|| anyhow::anyhow!("FIELDS"))?;
    let receipt = rows.get("receipt").ok_or_else(|| anyhow::anyhow!("FIELDS"))?;
    let verdict = rows.get("verdict").ok_or_else(|| anyhow::anyhow!("FIELDS"))?;

    // Component cross-field checks.
    let keep = require_i64_array(component, "new_to_old")?;
    let inverse = require_i64_array(component, "old_to_new")?;
    let protected = require_i64_array(component, "protected")?;
    let e_orig = require_i64_field(component, "e_original")?;
    let top_k = require_i64_field(component, "k")?;
    let max_keep = keep.iter().copied().max().unwrap_or(-1);
    let keep_len_i64 = i64::try_from(keep.len()).unwrap_or(i64::MAX);
    let inv_len_i64 = i64::try_from(inverse.len()).unwrap_or(i64::MAX);
    if inv_len_i64 != e_orig || top_k > keep_len_i64 || keep_len_i64 > e_orig || max_keep >= e_orig {
        bail!("ROUTING");
    }
    let keep_set: BTreeSet<i64> = keep.iter().copied().collect();
    if !protected.iter().all(|id| keep_set.contains(id)) {
        bail!("PROTECTED");
    }
    let mut expected_inverse = Vec::with_capacity(usize::try_from(e_orig).unwrap_or(0));
    for old_id in 0..e_orig {
        let mapped = keep
            .iter()
            .position(|&x| x == old_id)
            .and_then(|pos| i64::try_from(pos).ok())
            .unwrap_or(-1);
        expected_inverse.push(mapped);
    }
    if inverse != expected_inverse {
        bail!("INVERSE");
    }
    let channels = require_i64_matrix(component, "channels")?;
    if channels.len() != keep.len() {
        bail!("CHANNEL_COUNT");
    }
    let width_parent = require_i64_field(component, "width_parent")?;
    let width_child = require_i64_field(component, "width_child")?;
    for ch in &channels {
        let unique_len = ch.iter().copied().collect::<BTreeSet<_>>().len();
        let ch_len_i64 = i64::try_from(ch.len()).unwrap_or(i64::MAX);
        if ch_len_i64 != width_child || ch.iter().any(|&m| m >= width_parent) || unique_len != ch.len() {
            bail!("CHANNELS");
        }
    }
    if !require_bool_field(component, "shared_preserved")?
        || !require_bool_field(component, "standalone")?
        || require_i64_field(component, "parent_reads")? != 0
    {
        bail!("STANDALONE");
    }
    if require_str_field(component, "layout_in")? != require_str_field(component, "layout_out")?
        || require_str_field(component, "tie_break")? != "original_id"
    {
        bail!("LAYOUT");
    }

    // Handoff checks.
    if require_str_field(handoff, "evidence_kind")? != "fixture"
        || require_str_field(handoff, "status")? != "simulation_only"
    {
        bail!("CLASS");
    }
    if require_i64_field(handoff, "nonzero_hits")? <= 0
        || !require_bool_field(handoff, "mask_match")?
        || !require_bool_field(handoff, "revert_match")?
        || !require_bool_field(handoff, "access_granted")?
    {
        bail!("HANDOFF");
    }
    let roles: BTreeSet<String> = require_str_array(handoff, "data_roles")?.into_iter().collect();
    let expected_roles: BTreeSet<String> = ["train", "calibration", "dev"]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
    if roles != expected_roles {
        bail!("LEAK");
    }
    if require_str_field(handoff, "unrecovered_sha256")? == require_str_field(handoff, "teacher_sha256")? {
        bail!("BASELINE");
    }

    // Recipe checks.
    if require_str_field(recipe, "parameter_source_sha256")? != require_str_field(component, "payload_sha256")?
        || require_str_field(recipe, "teacher_sha256")? != require_str_field(handoff, "teacher_sha256")?
    {
        bail!("BINDING");
    }
    let tok_r = require_str_field(recipe, "train_tokenizer_sha256")?;
    if tok_r != require_str_field(component, "tokenizer_sha256")?
        || tok_r != require_str_field(handoff, "teacher_tokenizer_sha256")?
    {
        bail!("TOKENIZER");
    }
    let train_seeds = require_i64_array(recipe, "train_seeds")?;
    let max_ids = require_i64_array(recipe, "max_ids")?;
    if train_seeds.len() < 3 || require_i64_field(recipe, "k")? != top_k || max_ids != keep {
        bail!("TRAIN");
    }
    let training_subnets = require_i64_matrix(recipe, "training_subnets")?;
    let heldout_ids = require_i64_array(recipe, "heldout_ids")?;
    let mut norm_groups: Vec<Vec<i64>> = Vec::with_capacity(training_subnets.len() + 1);
    for group in &training_subnets {
        let mut sorted = group.clone();
        sorted.sort_unstable();
        norm_groups.push(sorted);
    }
    let mut heldout_sorted = heldout_ids;
    heldout_sorted.sort_unstable();
    norm_groups.push(heldout_sorted);
    let unique_groups: BTreeSet<Vec<i64>> = norm_groups.iter().cloned().collect();
    if unique_groups.len() != norm_groups.len() {
        bail!("HELDOUT");
    }
    let mut keep_sorted = keep;
    keep_sorted.sort_unstable();
    let train_only_slice = norm_groups
        .get(..training_subnets.len())
        .ok_or_else(|| anyhow::anyhow!("MAX_PATH"))?;
    if !train_only_slice.contains(&keep_sorted) {
        bail!("MAX_PATH");
    }
    for group in &norm_groups {
        let group_len_i64 = i64::try_from(group.len()).unwrap_or(i64::MAX);
        let group_set: BTreeSet<i64> = group.iter().copied().collect();
        if group_len_i64 < top_k
            || group_len_i64 > keep_len_i64
            || !protected.iter().all(|p| group_set.contains(p))
            || !group_set.is_subset(&keep_set)
        {
            bail!("SUBNET");
        }
    }
    let trainable: BTreeSet<String> = require_str_array(recipe, "trainable")?.into_iter().collect();
    let frozen: BTreeSet<String> = require_str_array(recipe, "frozen")?.into_iter().collect();
    if !trainable.is_disjoint(&frozen) {
        bail!("ALIAS");
    }
    if require_bool_field(recipe, "uses_holdout_feedback")? || !require_bool_field(recipe, "stop_teacher_grad")? {
        bail!("TEACHER");
    }

    // Study checks.
    let study_seeds = require_i64_array(study, "seeds")?;
    if study_seeds != train_seeds
        || require_str_field(study, "split")? != "dev"
        || require_bool_field(study, "paid_allowed")?
    {
        bail!("STUDY");
    }
    let cand_s = require_str_field(study, "candidate_sha256")?;
    let ctrl_s = require_str_field(study, "control_sha256")?;
    if cand_s == ctrl_s {
        bail!("SELF_COMPARISON");
    }

    // Receipt checks.
    if require_str_field(receipt, "candidate_sha256")? != cand_s
        || require_str_field(receipt, "control_sha256")? != ctrl_s
    {
        bail!("CANDIDATE");
    }
    let lease_epoch = require_i64_field(study, "lease_epoch")?;
    if require_i64_field(receipt, "expected_epoch")? != lease_epoch
        || require_i64_field(receipt, "observed_epoch")? != lease_epoch
    {
        bail!("STALE");
    }
    if require_str_field(receipt, "actual_backend")? != require_str_field(study, "backend")?
        || require_i64_field(receipt, "executed_nodes")? <= 0
    {
        bail!("BACKEND");
    }
    let spent = require_i64_field(receipt, "spent_millis")?;
    let outstanding = require_i64_field(receipt, "outstanding_millis")?;
    let budget = require_i64_field(study, "budget_millis")?;
    if spent.saturating_add(outstanding) > budget {
        bail!("BUDGET");
    }

    let projects = require_str_array(study, "projects")?;
    let mut expected_pairs = BTreeSet::new();
    for arm in ["control", "candidate"] {
        for project in &projects {
            for &seed in &study_seeds {
                expected_pairs.insert((arm.to_owned(), project.clone(), seed));
            }
        }
    }
    let outcomes = receipt
        .as_object()
        .and_then(|o| o.get("outcomes"))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    let mut actual_pairs = BTreeSet::new();
    let mut totals: BTreeMap<(String, String, i64), i64> = BTreeMap::new();
    for item in outcomes {
        let arm = require_str_field(item, "arm")?.to_owned();
        let project = require_str_field(item, "project")?.to_owned();
        let seed = require_i64_field(item, "seed")?;
        let success = i64::from(require_bool_field(item, "success")?);
        actual_pairs.insert((arm.clone(), project.clone(), seed));
        totals.insert((arm, project, seed), success);
    }
    if actual_pairs != expected_pairs || actual_pairs.len() != outcomes.len() {
        bail!("PAIR_SET");
    }

    // Verdict checks.
    let runner = require_str_field(receipt, "runner")?;
    let reviewer = require_str_field(verdict, "reviewer")?;
    let proposer = require_str_field(study, "proposer")?;
    if runner == reviewer || reviewer == proposer {
        bail!("REVIEW");
    }
    let release_allowed = require_bool_field(verdict, "release_allowed")?;
    let decision = require_str_field(verdict, "decision")?;
    if release_allowed || decision != "SIMULATION_ONLY" {
        bail!("RELEASE");
    }

    let mut delta: i64 = 0;
    for project in &projects {
        for &seed in &study_seeds {
            let cand_val = totals
                .get(&("candidate".to_owned(), project.clone(), seed))
                .copied()
                .ok_or_else(|| anyhow::anyhow!("PAIR_SET"))?;
            let ctrl_val = totals
                .get(&("control".to_owned(), project.clone(), seed))
                .copied()
                .ok_or_else(|| anyhow::anyhow!("PAIR_SET"))?;
            delta += cand_val - ctrl_val;
        }
    }
    let expected_denom = i64::try_from(expected_pairs.len() / 2).unwrap_or(0);
    let claimed_num = require_i64_field(verdict, "paired_delta_numerator")?;
    let claimed_denom = require_i64_field(verdict, "paired_delta_denominator")?;
    if delta != claimed_num || expected_denom != claimed_denom {
        bail!("AGGREGATE");
    }

    Ok(VerifiedContractChainSummary {
        mode: PURPOSE_FIXTURE_ONLY.to_owned(),
        digests,
        paired_delta_numerator: delta,
        paired_delta_denominator: expected_denom,
        release_allowed,
        decision: decision.to_owned(),
    })
}

fn validate_fixture_stage_schema(stage: &str, val: &Value) -> Result<()> {
    let obj = val.as_object().ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    match stage {
        "component" => {
            require_exact_keys(
                obj,
                &[
                    "schema",
                    "purpose",
                    "family",
                    "e_original",
                    "k",
                    "new_to_old",
                    "old_to_new",
                    "protected",
                    "shared_preserved",
                    "standalone",
                    "parent_reads",
                    "width_parent",
                    "width_child",
                    "channels",
                    "layout_in",
                    "layout_out",
                    "tie_break",
                    "payload_sha256",
                    "tokenizer_sha256",
                ],
            )?;
            require_const_str(obj, "schema", SCHEMA_COMPONENT_V1)?;
            require_const_str(obj, "purpose", PURPOSE_FIXTURE_ONLY)?;
            require_const_str(obj, "family", "toy_sparse_swiglu")?;
            require_int_range(obj, "e_original", 1, MAX_INT_BOUND)?;
            require_int_range(obj, "k", 1, MAX_INT_BOUND)?;
            require_int_array_schema(obj, "new_to_old", 0, MAX_INT_BOUND, true)?;
            require_int_array_schema(obj, "old_to_new", -1, MAX_INT_BOUND, false)?;
            require_int_array_schema(obj, "protected", 0, MAX_INT_BOUND, true)?;
            require_bool(obj, "shared_preserved")?;
            require_bool(obj, "standalone")?;
            require_int_range(obj, "parent_reads", 0, MAX_INT_BOUND)?;
            require_int_range(obj, "width_parent", 1, MAX_INT_BOUND)?;
            require_int_range(obj, "width_child", 1, MAX_INT_BOUND)?;
            require_int_matrix_schema(obj, "channels", 0, MAX_INT_BOUND, true)?;
            require_non_empty_str(obj, "layout_in")?;
            require_non_empty_str(obj, "layout_out")?;
            require_non_empty_str(obj, "tie_break")?;
            require_sha256_str(obj, "payload_sha256")?;
            require_sha256_str(obj, "tokenizer_sha256")?;
        }
        "handoff" => {
            require_exact_keys(
                obj,
                &[
                    "schema",
                    "purpose",
                    "evidence_kind",
                    "status",
                    "nonzero_hits",
                    "mask_match",
                    "revert_match",
                    "access_granted",
                    "data_roles",
                    "teacher_sha256",
                    "teacher_tokenizer_sha256",
                    "unrecovered_sha256",
                    "negative_case_sha256",
                    "ablation_sha256",
                    "split_policy_sha256",
                    "previous_sha256",
                ],
            )?;
            require_const_str(obj, "schema", SCHEMA_HANDOFF_V1)?;
            require_const_str(obj, "purpose", PURPOSE_FIXTURE_ONLY)?;
            require_non_empty_str(obj, "evidence_kind")?;
            require_non_empty_str(obj, "status")?;
            require_int_range(obj, "nonzero_hits", 0, MAX_INT_BOUND)?;
            require_bool(obj, "mask_match")?;
            require_bool(obj, "revert_match")?;
            require_bool(obj, "access_granted")?;
            require_str_array_schema(obj, "data_roles", true)?;
            for k in [
                "teacher_sha256",
                "teacher_tokenizer_sha256",
                "unrecovered_sha256",
                "negative_case_sha256",
                "ablation_sha256",
                "split_policy_sha256",
                "previous_sha256",
            ] {
                require_sha256_str(obj, k)?;
            }
        }
        "recipe" => {
            require_exact_keys(
                obj,
                &[
                    "schema",
                    "purpose",
                    "parameter_source_sha256",
                    "teacher_sha256",
                    "train_tokenizer_sha256",
                    "train_seeds",
                    "k",
                    "max_ids",
                    "training_subnets",
                    "heldout_ids",
                    "trainable",
                    "frozen",
                    "uses_holdout_feedback",
                    "stop_teacher_grad",
                    "previous_sha256",
                ],
            )?;
            require_const_str(obj, "schema", SCHEMA_RECIPE_V1)?;
            require_const_str(obj, "purpose", PURPOSE_FIXTURE_ONLY)?;
            for k in [
                "parameter_source_sha256",
                "teacher_sha256",
                "train_tokenizer_sha256",
                "previous_sha256",
            ] {
                require_sha256_str(obj, k)?;
            }
            require_int_array_schema(obj, "train_seeds", 0, MAX_INT_BOUND, true)?;
            require_int_range(obj, "k", 1, MAX_INT_BOUND)?;
            require_int_array_schema(obj, "max_ids", 0, MAX_INT_BOUND, true)?;
            require_int_matrix_schema(obj, "training_subnets", 0, MAX_INT_BOUND, true)?;
            require_int_array_schema(obj, "heldout_ids", 0, MAX_INT_BOUND, true)?;
            require_str_array_schema(obj, "trainable", true)?;
            require_str_array_schema(obj, "frozen", true)?;
            require_bool(obj, "uses_holdout_feedback")?;
            require_bool(obj, "stop_teacher_grad")?;
        }
        "study" => {
            require_exact_keys(
                obj,
                &[
                    "schema",
                    "purpose",
                    "seeds",
                    "split",
                    "paid_allowed",
                    "candidate_sha256",
                    "control_sha256",
                    "projects",
                    "backend",
                    "budget_millis",
                    "lease_epoch",
                    "proposer",
                    "previous_sha256",
                ],
            )?;
            require_const_str(obj, "schema", SCHEMA_STUDY_V1)?;
            require_const_str(obj, "purpose", PURPOSE_FIXTURE_ONLY)?;
            require_int_array_schema(obj, "seeds", 0, MAX_INT_BOUND, true)?;
            require_non_empty_str(obj, "split")?;
            require_bool(obj, "paid_allowed")?;
            require_sha256_str(obj, "candidate_sha256")?;
            require_sha256_str(obj, "control_sha256")?;
            require_str_array_schema(obj, "projects", true)?;
            require_non_empty_str(obj, "backend")?;
            require_int_range(obj, "budget_millis", 0, MAX_INT_BOUND)?;
            require_int_range(obj, "lease_epoch", 0, MAX_INT_BOUND)?;
            require_non_empty_str(obj, "proposer")?;
            require_sha256_str(obj, "previous_sha256")?;
        }
        "receipt" => {
            require_exact_keys(
                obj,
                &[
                    "schema",
                    "purpose",
                    "candidate_sha256",
                    "control_sha256",
                    "expected_epoch",
                    "observed_epoch",
                    "actual_backend",
                    "executed_nodes",
                    "spent_millis",
                    "outstanding_millis",
                    "runner",
                    "outcomes",
                    "previous_sha256",
                ],
            )?;
            require_const_str(obj, "schema", SCHEMA_RECEIPT_V1)?;
            require_const_str(obj, "purpose", PURPOSE_FIXTURE_ONLY)?;
            require_sha256_str(obj, "candidate_sha256")?;
            require_sha256_str(obj, "control_sha256")?;
            require_int_range(obj, "expected_epoch", 0, MAX_INT_BOUND)?;
            require_int_range(obj, "observed_epoch", 0, MAX_INT_BOUND)?;
            require_non_empty_str(obj, "actual_backend")?;
            require_int_range(obj, "executed_nodes", 0, MAX_INT_BOUND)?;
            require_int_range(obj, "spent_millis", 0, MAX_INT_BOUND)?;
            require_int_range(obj, "outstanding_millis", 0, MAX_INT_BOUND)?;
            require_non_empty_str(obj, "runner")?;
            require_sha256_str(obj, "previous_sha256")?;
            let outcomes = obj
                .get("outcomes")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
            if outcomes.is_empty() || outcomes.len() > MAX_ARRAY_LEN {
                bail!("LENGTH");
            }
            for item in outcomes {
                let item_obj = item.as_object().ok_or_else(|| anyhow::anyhow!("TYPE"))?;
                require_exact_keys(item_obj, &["arm", "project", "seed", "success"])?;
                let arm = require_non_empty_str(item_obj, "arm")?;
                if arm != "control" && arm != "candidate" {
                    bail!("ENUM");
                }
                require_non_empty_str(item_obj, "project")?;
                require_int_range(item_obj, "seed", 0, MAX_INT_BOUND)?;
                require_bool(item_obj, "success")?;
            }
        }
        "verdict" => {
            require_exact_keys(
                obj,
                &[
                    "schema",
                    "purpose",
                    "reviewer",
                    "decision",
                    "release_allowed",
                    "paired_delta_numerator",
                    "paired_delta_denominator",
                    "previous_sha256",
                ],
            )?;
            require_const_str(obj, "schema", SCHEMA_VERDICT_V1)?;
            require_const_str(obj, "purpose", PURPOSE_FIXTURE_ONLY)?;
            require_non_empty_str(obj, "reviewer")?;
            require_non_empty_str(obj, "decision")?;
            require_bool(obj, "release_allowed")?;
            require_int_range(obj, "paired_delta_numerator", MIN_DELTA_BOUND, MAX_INT_BOUND)?;
            require_int_range(obj, "paired_delta_denominator", 1, MAX_INT_BOUND)?;
            require_sha256_str(obj, "previous_sha256")?;
        }
        _ => bail!("SCHEMA"),
    }
    Ok(())
}

fn require_exact_keys(obj: &serde_json::Map<String, Value>, expected: &[&str]) -> Result<()> {
    let actual: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    let wanted: BTreeSet<&str> = expected.iter().copied().collect();
    if actual != wanted {
        bail!("FIELDS");
    }
    Ok(())
}

fn require_const_str<'a>(obj: &'a serde_json::Map<String, Value>, key: &str, expected: &str) -> Result<&'a str> {
    let value = obj
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    if value != expected {
        bail!("CONST");
    }
    Ok(value)
}

fn require_non_empty_str<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Result<&'a str> {
    let value = obj
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    if value.is_empty() {
        bail!("EMPTY");
    }
    Ok(value)
}

fn require_sha256_str<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Result<&'a str> {
    let value = obj
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    if !is_lower_hex_64(value) {
        bail!("PATTERN");
    }
    Ok(value)
}

fn require_bool(obj: &serde_json::Map<String, Value>, key: &str) -> Result<bool> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))
}

fn require_int_range(obj: &serde_json::Map<String, Value>, key: &str, min: i64, max: i64) -> Result<i64> {
    let num = obj
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    if num < min || num > max {
        bail!("RANGE");
    }
    Ok(num)
}

fn require_int_array_schema(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    min: i64,
    max: i64,
    unique: bool,
) -> Result<()> {
    let arr = obj
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    if arr.is_empty() || arr.len() > MAX_ARRAY_LEN {
        bail!("LENGTH");
    }
    let mut seen = BTreeSet::new();
    for item in arr {
        let num = item.as_i64().ok_or_else(|| anyhow::anyhow!("TYPE"))?;
        if num < min || num > max {
            bail!("RANGE");
        }
        if unique && !seen.insert(num) {
            bail!("DUPLICATE");
        }
    }
    Ok(())
}

fn require_int_matrix_schema(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    min: i64,
    max: i64,
    unique_inner: bool,
) -> Result<()> {
    let outer = obj
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    if outer.is_empty() || outer.len() > MAX_ARRAY_LEN {
        bail!("LENGTH");
    }
    for row in outer {
        let inner = row.as_array().ok_or_else(|| anyhow::anyhow!("TYPE"))?;
        if inner.is_empty() || inner.len() > MAX_ARRAY_LEN {
            bail!("LENGTH");
        }
        let mut seen = BTreeSet::new();
        for item in inner {
            let num = item.as_i64().ok_or_else(|| anyhow::anyhow!("TYPE"))?;
            if num < min || num > max {
                bail!("RANGE");
            }
            if unique_inner && !seen.insert(num) {
                bail!("DUPLICATE");
            }
        }
    }
    Ok(())
}

fn require_str_array_schema(obj: &serde_json::Map<String, Value>, key: &str, unique: bool) -> Result<()> {
    let arr = obj
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    if arr.is_empty() || arr.len() > MAX_ARRAY_LEN {
        bail!("LENGTH");
    }
    let mut seen = BTreeSet::new();
    for item in arr {
        let s = item.as_str().ok_or_else(|| anyhow::anyhow!("TYPE"))?;
        if s.is_empty() {
            bail!("EMPTY");
        }
        if unique && !seen.insert(s) {
            bail!("DUPLICATE");
        }
    }
    Ok(())
}

fn require_str_field<'a>(val: &'a Value, key: &str) -> Result<&'a str> {
    val.as_object()
        .and_then(|o| o.get(key))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))
}

fn require_i64_field(val: &Value, key: &str) -> Result<i64> {
    val.as_object()
        .and_then(|o| o.get(key))
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))
}

fn require_bool_field(val: &Value, key: &str) -> Result<bool> {
    val.as_object()
        .and_then(|o| o.get(key))
        .and_then(Value::as_bool)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))
}

fn require_i64_array(val: &Value, key: &str) -> Result<Vec<i64>> {
    let arr = val
        .as_object()
        .and_then(|o| o.get(key))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    arr.iter()
        .map(|item| item.as_i64().ok_or_else(|| anyhow::anyhow!("TYPE")))
        .collect()
}

fn require_i64_matrix(val: &Value, key: &str) -> Result<Vec<Vec<i64>>> {
    let arr = val
        .as_object()
        .and_then(|o| o.get(key))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    arr.iter()
        .map(|row| {
            row.as_array()
                .ok_or_else(|| anyhow::anyhow!("TYPE"))?
                .iter()
                .map(|item| item.as_i64().ok_or_else(|| anyhow::anyhow!("TYPE")))
                .collect()
        })
        .collect()
}

fn require_str_array(val: &Value, key: &str) -> Result<Vec<String>> {
    let arr = val
        .as_object()
        .and_then(|o| o.get(key))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("TYPE"))?;
    arr.iter()
        .map(|item| {
            item.as_str()
                .map(ToOwned::to_owned)
                .ok_or_else(|| anyhow::anyhow!("TYPE"))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// B01-B07 & B10 Cross-Repo Evidence Parity Primitives
// ---------------------------------------------------------------------------

/// Exact 1-to-1 join key binding a trajectory sample to its verification evidence (B04).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExactJoinKey {
    pub tenant: String,
    pub run_id: String,
    pub root_task: String,
    pub rollout_id: String,
    pub attempt: u32,
    pub sample_id: String,
    pub snapshot_id: String,
    pub split: TvSplitKind,
}

impl ExactJoinKey {
    pub fn validate(&self) -> Result<()> {
        for (name, val) in [
            ("tenant", self.tenant.as_str()),
            ("run_id", self.run_id.as_str()),
            ("root_task", self.root_task.as_str()),
            ("rollout_id", self.rollout_id.as_str()),
            ("sample_id", self.sample_id.as_str()),
            ("snapshot_id", self.snapshot_id.as_str()),
        ] {
            if val.trim().is_empty() {
                return Err(ResearchError::new(
                    ResearchErrorCode::SchemaInvalid,
                    format!("exact join key field `{name}` must not be empty"),
                )
                .with_field(name)
                .into());
            }
        }
        Ok(())
    }
}

/// Signed full-coverage split registry (B07) verifying authenticity and rejecting unregistered roots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedSplitRegistry {
    pub entries: Vec<TvSplitRegistryEntryV1>,
    pub registry_digest: String,
    pub signature: ExternalSignatureEnvelope,
}

impl SignedSplitRegistry {
    /// Sign a validated set of `TvSplitRegistryEntryV1` entries with HMAC-SHA256.
    pub fn sign(
        entries: Vec<TvSplitRegistryEntryV1>,
        key_id: impl Into<String>,
        signer: impl Into<String>,
        key: &[u8],
    ) -> Result<Self> {
        validate_split_registry_entries(&entries)?;
        let canonical = canonical_json_string(&serde_json::to_value(&entries)?)?;
        let registry_digest = crate::research::sha256_hex(canonical.as_bytes());
        let signature_hex = hmac_sha256_hex(key, canonical.as_bytes())?;
        Ok(Self {
            entries,
            registry_digest,
            signature: ExternalSignatureEnvelope {
                algorithm: "hmac-sha256".to_owned(),
                key_id: key_id.into(),
                signer: signer.into(),
                signature_hex,
            },
        })
    }

    /// Verify registry signature, digest, and zero cross-split overlap.
    pub fn verify(&self, key: &[u8]) -> Result<()> {
        validate_split_registry_entries(&self.entries)?;
        let canonical = canonical_json_string(&serde_json::to_value(&self.entries)?)?;
        let expected_digest = crate::research::sha256_hex(canonical.as_bytes());
        if self.registry_digest != expected_digest {
            return Err(ResearchError::new(
                ResearchErrorCode::ContractChainInvalid,
                "signed split registry digest mismatch",
            )
            .with_mismatch(expected_digest, self.registry_digest.clone())
            .into());
        }
        if self.signature.algorithm != "hmac-sha256"
            || !verify_hmac_sha256_hex(key, canonical.as_bytes(), &self.signature.signature_hex)?
        {
            return Err(ResearchError::new(
                ResearchErrorCode::UnauthorizedGrant,
                "signed split registry signature invalid",
            )
            .into());
        }
        Ok(())
    }

    /// Enforce full-coverage registration: reject any unregistered `root_task` or `split_group_id`.
    pub fn require_registered(
        &self,
        key: &[u8],
        root_task: &str,
        split_group_id: &str,
        expected_split: TvSplitKind,
    ) -> Result<()> {
        self.verify(key)?;
        verify_split_registry_coverage(&self.entries, root_task, split_group_id, expected_split)
    }
}

/// Trajectory item bound to an exact 1-to-1 join key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyedTrajectoryRow {
    pub join_key: ExactJoinKey,
    pub content_digest: String,
    pub body_preview: String,
}

/// Evidence item bound to an exact 1-to-1 join key and scheduler execution status.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyedEvidenceRow {
    pub join_key: ExactJoinKey,
    pub step_status: String,
    pub evidence: TvEvidenceV1,
}

/// Joined and admitted training/eval row produced by [`reconcile_exact_join`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReconciledEvidenceRow {
    pub join_key: ExactJoinKey,
    pub trajectory_digest: String,
    pub reward: TvRewardV1,
}

/// Summary of strict 1-to-1 evidence/trajectory reconciliation (B01-B07, B10).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExactJoinReconciliation {
    pub kept_positive_rft: Vec<ReconciledEvidenceRow>,
    pub kept_rl: Vec<ReconciledEvidenceRow>,
    pub quarantined: Vec<(ExactJoinKey, String)>,
    pub deduplicated_count: usize,
}

/// Strictly reconcile keyed trajectories and keyed verification evidence 1-to-1:
/// - Rejects scheduler `skipped` steps and sealed leakage markers (B10).
/// - Quarantines `sealed_test` before emitting training rows (B05).
/// - Requires full-coverage split registration when `split_registry` is provided (B07).
/// - Deduplicates identical `(join_key, content_digest)` and fails on conflicting digests (B04).
/// - Applies v2.1 reward truth table closing B01 (`repo_clean=false`) and B02 (exit 137).
pub fn reconcile_exact_join(
    trajectories: &[KeyedTrajectoryRow],
    evidences: &[KeyedEvidenceRow],
    split_registry: Option<(&SignedSplitRegistry, &[u8])>,
    sealed_sentinels: &BTreeSet<String>,
    allow_attributed_timeout_zero: bool,
) -> Result<ExactJoinReconciliation> {
    let mut dedup_trajectories: BTreeMap<ExactJoinKey, &KeyedTrajectoryRow> = BTreeMap::new();
    let mut deduplicated_count = 0usize;

    for row in trajectories {
        row.join_key.validate()?;
        if !is_lower_hex_64(&row.content_digest) {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                "trajectory content_digest must be 64-char lowercase hex",
            )
            .with_field("content_digest")
            .into());
        }
        if sealed_sentinels
            .iter()
            .any(|marker| !marker.is_empty() && row.body_preview.contains(marker.as_str()))
        {
            return Err(ResearchError::new(
                ResearchErrorCode::SealedLeakage,
                "sealed leakage marker detected in trajectory row",
            )
            .into());
        }
        if let Some(existing) = dedup_trajectories.get(&row.join_key) {
            if existing.content_digest == row.content_digest {
                deduplicated_count = deduplicated_count.saturating_add(1);
                continue;
            }
            return Err(ResearchError::new(
                ResearchErrorCode::IdempotencyConflict,
                "conflicting trajectory content_digest for identical ExactJoinKey",
            )
            .into());
        }
        dedup_trajectories.insert(row.join_key.clone(), row);
    }

    let mut dedup_evidences: BTreeMap<ExactJoinKey, &KeyedEvidenceRow> = BTreeMap::new();
    for ev_row in evidences {
        ev_row.join_key.validate()?;
        if ev_row.step_status.trim().eq_ignore_ascii_case("skipped") {
            return Err(ResearchError::new(
                ResearchErrorCode::SkippedNotAdmissible,
                "scheduler skipped step cannot satisfy research evidence admission",
            )
            .into());
        }
        if sealed_sentinels.iter().any(|marker| {
            !marker.is_empty()
                && (ev_row.evidence.root_task.contains(marker.as_str())
                    || ev_row.evidence.evidence_id.contains(marker.as_str()))
        }) {
            return Err(ResearchError::new(
                ResearchErrorCode::SealedLeakage,
                "sealed leakage marker detected in evidence record",
            )
            .into());
        }
        if let Some(existing) = dedup_evidences.get(&ev_row.join_key) {
            if existing.evidence == ev_row.evidence {
                deduplicated_count = deduplicated_count.saturating_add(1);
                continue;
            }
            return Err(ResearchError::new(
                ResearchErrorCode::IdempotencyConflict,
                "conflicting evidence payload for identical ExactJoinKey",
            )
            .into());
        }
        dedup_evidences.insert(ev_row.join_key.clone(), ev_row);
    }

    let mut kept_positive_rft = Vec::new();
    let mut kept_rl = Vec::new();
    let mut quarantined = Vec::new();

    for (key, traj) in &dedup_trajectories {
        if key.split == TvSplitKind::SealedTest {
            quarantined.push((key.clone(), "quarantined_sealed_test_split".to_owned()));
            continue;
        }
        let Some(ev_row) = dedup_evidences.get(key) else {
            quarantined.push((key.clone(), "quarantined_missing_evidence_for_join_key".to_owned()));
            continue;
        };
        if validate_tv_evidence_v1(&ev_row.evidence).is_err()
            || ev_row.evidence.run_id != key.run_id
            || ev_row.evidence.root_task != key.root_task
            || ev_row.evidence.rollout_id != key.rollout_id
            || ev_row.evidence.snapshot_id != key.snapshot_id
        {
            quarantined.push((key.clone(), "quarantined_join_identity_mismatch".to_owned()));
            continue;
        }
        if let Some((registry, signing_key)) = split_registry
            && registry
                .require_registered(
                    signing_key,
                    &ev_row.evidence.root_task,
                    &ev_row.evidence.rollout_group_id,
                    key.split,
                )
                .is_err()
        {
            return Err(ResearchError::new(
                ResearchErrorCode::HoldoutExposed,
                format!(
                    "unregistered or split-conflicting root_task `{}` / group `{}` rejected by signed split registry",
                    ev_row.evidence.root_task, ev_row.evidence.rollout_group_id
                ),
            )
            .into());
        }
        let reward = evaluate_reward_truth_v2_1(&ev_row.evidence, allow_attributed_timeout_zero);
        if !reward.evidence_valid {
            quarantined.push((key.clone(), reward.reason));
            continue;
        }
        let reconciled = ReconciledEvidenceRow {
            join_key: key.clone(),
            trajectory_digest: traj.content_digest.clone(),
            reward: reward.clone(),
        };
        if reward.eligible_rft && reward.total == Some(1.0) {
            kept_positive_rft.push(reconciled.clone());
        }
        if reward.eligible_rl {
            kept_rl.push(reconciled);
        }
    }

    Ok(ExactJoinReconciliation {
        kept_positive_rft,
        kept_rl,
        quarantined,
        deduplicated_count,
    })
}

#[cfg(test)]
#[path = "contracts_tests.rs"]
mod tests;
