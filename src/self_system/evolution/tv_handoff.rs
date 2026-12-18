//! Unified Tensvode `tv-handoff/v1` manifest parser and validator shared between
//! model-compose (`tensvode_model_ir::handoff::AHandoffManifest`) and quant-recovery
//! (`tensvode_quant_recovery::handoff::AHandoffManifest`) pipelines.
//!
//! Enforces strict holdout/sealed data-role isolation (`HOLDOUT_EXPOSED`), bijective
//! per-layer `surgery_map` indices, approved variant membership, disjoint unseen
//! subnet combinations, non-fixture production boundaries, and canonical SHA-256 digests.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::research::{ResearchError, ResearchErrorCode, canonical_serialize_sha256, is_lower_hex_64};
use crate::self_system::evolution::tv_contracts::verify_no_duplicate_json_keys;

/// Authoritative schema identifier for unified Tensvode A->B handoff manifests.
pub const SCHEMA_TV_HANDOFF_V1: &str = "tv-handoff/v1";

/// Forbidden data-role tokens that must never cross into A->B handoff manifests.
const FORBIDDEN_DATA_ROLES: [&str; 5] = ["sealed", "sealed_test", "holdout", "test", "blind"];

/// Distinguishes model-compose vs quant-recovery handoffs inside the unified `tv-handoff/v1` schema.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TvHandoffKind {
    #[default]
    ModelCompose,
    QuantRecovery,
}

/// Approved quantized variant metadata carried by a quant-recovery `tv-handoff/v1` manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvApprovedVariantEntry {
    pub param_key_id: String,
    pub variant_id: String,
    pub format_id: String,
    pub bpw_x100: u32,
    pub measured_latency_us: u64,
    pub measured_bytes: u64,
    pub device_fingerprint: String,
}

impl TvApprovedVariantEntry {
    /// Canonical variant selector string `"<param_key_id>@<variant_id>"`.
    #[must_use]
    pub fn selector(&self) -> String {
        format!("{}@{}", self.param_key_id.trim(), self.variant_id.trim())
    }
}

/// Accepts either a map (`{"train": "sha...", "calibration": "sha..."}`) or an array
/// (`["train", "calibration", "dev"]`) for `data_roles`, normalizing both into a `BTreeMap`.
fn deserialize_data_roles<'de, D>(deserializer: D) -> std::result::Result<BTreeMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum RolesWire {
        Map(BTreeMap<String, String>),
        List(Vec<String>),
    }
    match RolesWire::deserialize(deserializer)? {
        RolesWire::Map(map) => Ok(map),
        RolesWire::List(list) => {
            let mut out = BTreeMap::new();
            for role in list {
                let key = role.trim().to_owned();
                out.insert(key.clone(), key);
            }
            Ok(out)
        }
    }
}

const fn default_handoff_version() -> u32 {
    1
}

/// Unified `tv-handoff/v1` manifest (`AHandoffManifest`) covering both model-compose and
/// quant-recovery pipelines without divergent structs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TvHandoffManifestV1 {
    pub schema: String,
    #[serde(default = "default_handoff_version")]
    pub version: u32,
    #[serde(default)]
    pub kind: TvHandoffKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_sha256: Option<String>,
    // Model-compose handoff fields
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teacher_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teacher_tokenizer_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unrecovered_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonzero_hits: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask_match: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_match: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_granted: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_artifacts: Vec<String>,
    // Phase 1 extended identity digests
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_graph_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev_head_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quant_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abliteration_patch_sha256: Option<String>,
    // Quant-recovery handoff fields
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_package_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approved_variants: Vec<TvApprovedVariantEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_subnet_combinations: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unseen_combination_ids: BTreeSet<String>,
    // Shared isolation & surgery-map invariants
    #[serde(default, deserialize_with = "deserialize_data_roles")]
    pub data_roles: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub surgery_map: BTreeMap<String, Vec<u32>>,
}

/// Verified summary emitted by [`validate_tv_handoff_v1`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvHandoffValidationReport {
    pub schema: String,
    pub kind: TvHandoffKind,
    pub canonical_sha256: String,
    pub data_role_count: usize,
    pub approved_variant_count: usize,
    pub allowed_combination_count: usize,
    pub surgery_layer_count: usize,
}

fn check_optional_sha(field: &str, value: Option<&str>) -> Result<()> {
    if let Some(raw) = value {
        if !is_lower_hex_64(raw) {
            return Err(ResearchError::new(
                ResearchErrorCode::SchemaInvalid,
                format!("handoff field `{field}` must be a 64-char lowercase hex SHA-256"),
            )
            .with_field(field)
            .into());
        }
    }
    Ok(())
}

fn check_required_sha<'a>(field: &str, value: Option<&'a str>) -> Result<&'a str> {
    let raw = value.ok_or_else(|| {
        ResearchError::new(
            ResearchErrorCode::SchemaInvalid,
            format!("handoff missing required digest field `{field}`"),
        )
        .with_field(field)
    })?;
    if !is_lower_hex_64(raw) {
        return Err(ResearchError::new(
            ResearchErrorCode::SchemaInvalid,
            format!("handoff field `{field}` must be a 64-char lowercase hex SHA-256"),
        )
        .with_field(field)
        .into());
    }
    Ok(raw)
}

fn is_forbidden_role_token(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    FORBIDDEN_DATA_ROLES
        .iter()
        .any(|forbidden| lower == *forbidden || lower.contains(forbidden))
}

/// Strictly parse UTF-8 JSON into [`TvHandoffManifestV1`] (rejecting duplicate keys and unknown
/// fields) and validate all unified `tv-handoff/v1` invariants.
pub fn parse_and_validate_tv_handoff_v1(
    raw: &str,
    production_mode: bool,
) -> Result<(TvHandoffManifestV1, TvHandoffValidationReport)> {
    verify_no_duplicate_json_keys(raw)?;
    let value: Value = serde_json::from_str(raw).context("failed parsing tv-handoff/v1 JSON")?;
    let mut manifest: TvHandoffManifestV1 =
        serde_json::from_value(value).context("failed decoding unified tv-handoff/v1 manifest")?;
    // Auto-detect QuantRecovery when caller omitted explicit `kind` but supplied `base_package_digest`.
    if manifest.base_package_digest.is_some() && manifest.parent_digest.is_none() {
        manifest.kind = TvHandoffKind::QuantRecovery;
    }
    let report = validate_tv_handoff_v1(&manifest, production_mode)?;
    Ok((manifest, report))
}

/// Validate unified `tv-handoff/v1` invariants across both `ModelCompose` and `QuantRecovery`
/// handoffs.
pub fn validate_tv_handoff_v1(
    manifest: &TvHandoffManifestV1,
    production_mode: bool,
) -> Result<TvHandoffValidationReport> {
    if manifest.schema != SCHEMA_TV_HANDOFF_V1 {
        return Err(ResearchError::new(
            ResearchErrorCode::SchemaInvalid,
            format!(
                "unsupported handoff schema `{}` (expected `{SCHEMA_TV_HANDOFF_V1}`)",
                manifest.schema
            ),
        )
        .with_field("schema")
        .into());
    }
    if manifest.version != 1 {
        return Err(ResearchError::new(
            ResearchErrorCode::SchemaInvalid,
            format!("unsupported handoff version `{}` (expected 1)", manifest.version),
        )
        .with_field("version")
        .into());
    }
    if production_mode && manifest.purpose.as_deref() == Some("fixture_only") {
        return Err(ResearchError::new(
            ResearchErrorCode::SchemaInvalid,
            "fixture_only tv-handoff/v1 manifest is forbidden in production admission",
        )
        .with_field("purpose")
        .into());
    }

    // Data-role holdout isolation (HOLDOUT_EXPOSED).
    if manifest.data_roles.is_empty() {
        return Err(ResearchError::new(
            ResearchErrorCode::SchemaInvalid,
            "tv-handoff/v1 data_roles must not be empty",
        )
        .with_field("data_roles")
        .into());
    }
    for (role_key, role_val) in &manifest.data_roles {
        if is_forbidden_role_token(role_key) || is_forbidden_role_token(role_val) {
            return Err(ResearchError::new(
                ResearchErrorCode::HoldoutExposed,
                format!("forbidden holdout/sealed data role exposed in tv-handoff/v1: `{role_key}`"),
            )
            .with_field("data_roles")
            .into());
        }
    }

    // Bijective per-layer surgery_map validation.
    for (layer_key, new_to_old) in &manifest.surgery_map {
        if layer_key.trim().is_empty() || new_to_old.is_empty() {
            return Err(ResearchError::new(
                ResearchErrorCode::MapNotBijective,
                format!("surgery_map layer `{layer_key}` must be non-empty"),
            )
            .with_field("surgery_map")
            .into());
        }
        let unique: BTreeSet<u32> = new_to_old.iter().copied().collect();
        if unique.len() != new_to_old.len() {
            return Err(ResearchError::new(
                ResearchErrorCode::MapNotBijective,
                format!("surgery_map layer `{layer_key}` contains duplicate expert indices"),
            )
            .with_field("surgery_map")
            .into());
        }
    }

    // Optional extended identity digests.
    check_optional_sha("previous_sha256", manifest.previous_sha256.as_deref())?;
    check_optional_sha("compose_graph_sha256", manifest.compose_graph_sha256.as_deref())?;
    check_optional_sha("jev_head_sha256", manifest.jev_head_sha256.as_deref())?;
    check_optional_sha(
        "abliteration_patch_sha256",
        manifest.abliteration_patch_sha256.as_deref(),
    )?;

    match manifest.kind {
        TvHandoffKind::ModelCompose => {
            let _parent = check_required_sha("parent_digest", manifest.parent_digest.as_deref())?;
            let teacher = check_required_sha("teacher_digest", manifest.teacher_digest.as_deref())?;
            let _tok = check_required_sha("teacher_tokenizer_sha256", manifest.teacher_tokenizer_sha256.as_deref())?;
            let unrecovered = check_required_sha("unrecovered_digest", manifest.unrecovered_digest.as_deref())?;
            if unrecovered == teacher {
                bail!("BASELINE: unrecovered_digest must differ from teacher_digest");
            }
            if manifest.nonzero_hits.unwrap_or(0) == 0
                || manifest.mask_match != Some(true)
                || manifest.revert_match != Some(true)
                || manifest.access_granted != Some(true)
            {
                return Err(ResearchError::new(
                    ResearchErrorCode::ContractChainInvalid,
                    "model_compose handoff requires nonzero_hits > 0, mask_match, revert_match, and access_granted",
                )
                .into());
            }
        }
        TvHandoffKind::QuantRecovery => {
            let _base = check_required_sha("base_package_digest", manifest.base_package_digest.as_deref())?;
            if manifest.approved_variants.is_empty() {
                return Err(ResearchError::new(
                    ResearchErrorCode::SchemaInvalid,
                    "quant_recovery handoff requires at least one approved_variants entry",
                )
                .with_field("approved_variants")
                .into());
            }
            let mut approved_selectors = BTreeSet::new();
            for entry in &manifest.approved_variants {
                if entry.param_key_id.trim().is_empty()
                    || entry.format_id.trim().is_empty()
                    || entry.device_fingerprint.trim().is_empty()
                {
                    return Err(ResearchError::new(
                        ResearchErrorCode::SchemaInvalid,
                        "approved_variants entry requires non-empty param_key_id, format_id, and device_fingerprint",
                    )
                    .with_field("approved_variants")
                    .into());
                }
                check_required_sha("approved_variants.variant_id", Some(&entry.variant_id))?;
                let sel = entry.selector();
                if !approved_selectors.insert(sel.clone()) {
                    return Err(ResearchError::new(
                        ResearchErrorCode::SchemaInvalid,
                        format!("duplicate approved variant selector `{sel}`"),
                    )
                    .with_field("approved_variants")
                    .into());
                }
            }
            for combo in &manifest.allowed_subnet_combinations {
                if combo.is_empty() {
                    return Err(ResearchError::new(
                        ResearchErrorCode::SchemaInvalid,
                        "allowed_subnet_combinations entries must not be empty",
                    )
                    .with_field("allowed_subnet_combinations")
                    .into());
                }
                for sel in combo {
                    if !approved_selectors.contains(sel) {
                        return Err(ResearchError::new(
                            ResearchErrorCode::ContractChainInvalid,
                            format!("subnet combination references unapproved variant `{sel}`"),
                        )
                        .with_field("allowed_subnet_combinations")
                        .into());
                    }
                }
                let combo_id = combo.join("|");
                if manifest.unseen_combination_ids.contains(&combo_id) {
                    return Err(ResearchError::new(
                        ResearchErrorCode::HoldoutExposed,
                        format!("allowed subnet combination `{combo_id}` overlaps unseen_combination_ids"),
                    )
                    .with_field("unseen_combination_ids")
                    .into());
                }
            }
        }
    }

    let canonical_sha256 = canonical_serialize_sha256(manifest)?;
    Ok(TvHandoffValidationReport {
        schema: manifest.schema.clone(),
        kind: manifest.kind,
        canonical_sha256,
        data_role_count: manifest.data_roles.len(),
        approved_variant_count: manifest.approved_variants.len(),
        allowed_combination_count: manifest.allowed_subnet_combinations.len(),
        surgery_layer_count: manifest.surgery_map.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hex64(ch: char) -> String {
        std::iter::repeat_n(ch, 64).collect()
    }

    #[test]
    fn unified_handoff_validates_both_compose_and_quant_recovery() {
        let compose_raw = serde_json::to_string(&json!({
            "schema": "tv-handoff/v1",
            "version": 1,
            "kind": "model_compose",
            "purpose": "production",
            "parent_digest": hex64('1'),
            "teacher_digest": hex64('2'),
            "teacher_tokenizer_sha256": hex64('3'),
            "unrecovered_digest": hex64('4'),
            "nonzero_hits": 12,
            "mask_match": true,
            "revert_match": true,
            "access_granted": true,
            "compose_graph_sha256": hex64('a'),
            "jev_head_sha256": hex64('b'),
            "data_roles": ["train", "calibration", "dev"],
            "surgery_map": {"layer.0.experts": [0, 2, 4, 7]}
        }))
        .expect("serialize compose");
        let (compose, report) = parse_and_validate_tv_handoff_v1(&compose_raw, true).expect("valid compose handoff");
        assert_eq!(compose.kind, TvHandoffKind::ModelCompose);
        assert_eq!(report.surgery_layer_count, 1);
        assert_eq!(report.data_role_count, 3);

        let v_id = hex64('9');
        let sel = format!("layers.0.mlp.down_proj@{v_id}");
        let quant_raw = serde_json::to_string(&json!({
            "schema": "tv-handoff/v1",
            "base_package_digest": hex64('5'),
            "quant_codec": "tvqpack-ih4-v1",
            "approved_variants": [{
                "param_key_id": "layers.0.mlp.down_proj",
                "variant_id": v_id,
                "format_id": "ih4_swar",
                "bpw_x100": 225,
                "measured_latency_us": 420,
                "measured_bytes": 1_048_576,
                "device_fingerprint": "apple-m5-max"
            }],
            "allowed_subnet_combinations": [[sel]],
            "unseen_combination_ids": ["layers.0.mlp.down_proj@other"],
            "data_roles": {"train": "sha-train", "calibration": "sha-cal"}
        }))
        .expect("serialize quant");
        let (quant, q_report) = parse_and_validate_tv_handoff_v1(&quant_raw, true).expect("valid quant handoff");
        assert_eq!(quant.kind, TvHandoffKind::QuantRecovery);
        assert_eq!(q_report.approved_variant_count, 1);
        assert_eq!(q_report.allowed_combination_count, 1);
    }

    #[test]
    fn unified_handoff_rejects_holdout_exposure_non_bijective_map_and_unseen_overlap() {
        let holdout_raw = serde_json::to_string(&json!({
            "schema": "tv-handoff/v1",
            "base_package_digest": hex64('5'),
            "approved_variants": [{
                "param_key_id": "k",
                "variant_id": hex64('6'),
                "format_id": "ih4",
                "bpw_x100": 225,
                "measured_latency_us": 100,
                "measured_bytes": 4096,
                "device_fingerprint": "m5"
            }],
            "allowed_subnet_combinations": [],
            "data_roles": {"sealed_test": "leaked"}
        }))
        .expect("serialize");
        let err = parse_and_validate_tv_handoff_v1(&holdout_raw, true).expect_err("holdout rejected");
        assert!(err.to_string().contains("HOLDOUT_EXPOSED"));

        let dup_map_raw = serde_json::to_string(&json!({
            "schema": "tv-handoff/v1",
            "base_package_digest": hex64('5'),
            "approved_variants": [{
                "param_key_id": "k",
                "variant_id": hex64('6'),
                "format_id": "ih4",
                "bpw_x100": 225,
                "measured_latency_us": 100,
                "measured_bytes": 4096,
                "device_fingerprint": "m5"
            }],
            "data_roles": {"train": "ok"},
            "surgery_map": {"layer.1": [0, 2, 2]}
        }))
        .expect("serialize");
        let err2 = parse_and_validate_tv_handoff_v1(&dup_map_raw, true).expect_err("non-bijective map rejected");
        assert!(err2.to_string().contains("MAP_NOT_BIJECTIVE"));

        let sel = format!("k@{}", hex64('6'));
        let overlap_raw = serde_json::to_string(&json!({
            "schema": "tv-handoff/v1",
            "base_package_digest": hex64('5'),
            "approved_variants": [{
                "param_key_id": "k",
                "variant_id": hex64('6'),
                "format_id": "ih4",
                "bpw_x100": 225,
                "measured_latency_us": 100,
                "measured_bytes": 4096,
                "device_fingerprint": "m5"
            }],
            "allowed_subnet_combinations": [[sel]],
            "unseen_combination_ids": [sel],
            "data_roles": {"train": "ok"}
        }))
        .expect("serialize");
        let err3 = parse_and_validate_tv_handoff_v1(&overlap_raw, true).expect_err("unseen overlap rejected");
        assert!(err3.to_string().contains("HOLDOUT_EXPOSED"));
    }
}
