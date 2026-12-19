//! Scientific research lifecycle, contracts, study preregistration, lease/budget control,
//! Tensvode execution dispatch, budgeted planning, independent review, reproduction,
//! claim tracking, and revocation propagation.
//!
//! Ordinary OpenPRX agent paths remain unrestricted (`AutonomyLevel::Full` by default).
//! This module provides explicit scientific-integrity contracts for `prx research` workflows.

pub mod analysis;
pub mod claims;
pub mod cli;
pub mod contracts;
pub mod dashboard;
pub mod joint_regression;
pub mod joint_regression_live;
#[cfg(test)]
mod joint_regression_live_tests;
pub mod lease;
pub mod planner;
pub mod protocol;
pub mod reporting;
pub mod runner;
pub mod sources;
pub mod tv_tune_adapter;
#[cfg(test)]
mod tv_tune_adapter_tests;

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::self_system::evolution::tv_contracts::verify_no_duplicate_json_keys;

/// Default model context baseline (`1M` = `1,048,576` tokens).
pub const BASELINE_CONTEXT_TOKENS: u64 = 1_048_576;

/// Canonical JSON digest algorithm version tag.
pub const CANONICAL_DIGEST_ALGO_V1: &str = "canonical-json-sha256-v1";

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Stable research-layer error codes matching the TV-PRX A-to-B specification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResearchErrorCode {
    MapNotBijective,
    ParentDependency,
    HoldoutExposed,
    ReceiptIncomplete,
    LeaseExpired,
    ProviderUnknown,
    SelfReview,
    PowerRevoked,
    ArtifactRevoked,
    SchemaInvalid,
    ContractChainInvalid,
    IdempotencyConflict,
    BudgetExceeded,
    UnauthorizedGrant,
    BindingMismatch,
    ImmutableViolation,
    DuplicateHypothesis,
    SealedLeakage,
    SkippedNotAdmissible,
    FigureUnlinked,
}

impl ResearchErrorCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MapNotBijective => "MAP_NOT_BIJECTIVE",
            Self::ParentDependency => "PARENT_DEPENDENCY",
            Self::HoldoutExposed => "HOLDOUT_EXPOSED",
            Self::ReceiptIncomplete => "RECEIPT_INCOMPLETE",
            Self::LeaseExpired => "LEASE_EXPIRED",
            Self::ProviderUnknown => "PROVIDER_UNKNOWN",
            Self::SelfReview => "SELF_REVIEW",
            Self::PowerRevoked => "POWER_REVOKED",
            Self::ArtifactRevoked => "ARTIFACT_REVOKED",
            Self::SchemaInvalid => "SCHEMA_INVALID",
            Self::ContractChainInvalid => "CONTRACT_CHAIN_INVALID",
            Self::IdempotencyConflict => "IDEMPOTENCY_CONFLICT",
            Self::BudgetExceeded => "BUDGET_EXCEEDED",
            Self::UnauthorizedGrant => "UNAUTHORIZED_GRANT",
            Self::BindingMismatch => "BINDING_MISMATCH",
            Self::ImmutableViolation => "IMMUTABLE_VIOLATION",
            Self::DuplicateHypothesis => "DUPLICATE_HYPOTHESIS",
            Self::SealedLeakage => "SEALED_LEAKAGE",
            Self::SkippedNotAdmissible => "SKIPPED_NOT_ADMISSIBLE",
            Self::FigureUnlinked => "FIGURE_UNLINKED",
        }
    }
}

/// Structured machine-readable research error payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchError {
    pub code: ResearchErrorCode,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual: Option<String>,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
}

impl ResearchError {
    #[must_use]
    pub fn new(code: ResearchErrorCode, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
            field_path: None,
            expected: None,
            actual: None,
            retryable: matches!(code, ResearchErrorCode::ProviderUnknown),
            request_id: None,
            evidence_ref: None,
        }
    }

    #[must_use]
    pub fn with_field(mut self, field_path: impl Into<String>) -> Self {
        self.field_path = Some(field_path.into());
        self
    }

    #[must_use]
    pub fn with_mismatch(mut self, expected: impl Into<String>, actual: impl Into<String>) -> Self {
        self.expected = Some(expected.into());
        self.actual = Some(actual.into());
        self
    }

    #[must_use]
    pub fn with_evidence_ref(mut self, evidence_ref: impl Into<String>) -> Self {
        self.evidence_ref = Some(evidence_ref.into());
        self
    }
}

impl fmt::Display for ResearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.reason)?;
        if let Some(ref field) = self.field_path {
            write!(f, " (field={field})")?;
        }
        if let (Some(expected), Some(actual)) = (&self.expected, &self.actual) {
            write!(f, " [expected={expected}, actual={actual}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for ResearchError {}

/// Compute lowercase 64-character hex SHA-256 digest of raw bytes.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Return `true` when `value` is an exact 64-character lowercase hexadecimal digest.
#[must_use]
pub fn is_lower_hex_64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Parse UTF-8 JSON strictly, rejecting duplicate keys at every nesting depth and trailing garbage.
pub fn parse_json_value_strict(raw: &str) -> Result<Value> {
    verify_no_duplicate_json_keys(raw)?;
    let value: Value = serde_json::from_str(raw).context("failed strict JSON parse")?;
    Ok(value)
}

/// Read and strictly parse a UTF-8 JSON file, rejecting duplicate keys and syntax errors.
pub fn read_json_value_strict(path: &Path) -> Result<Value> {
    let raw = fs::read_to_string(path).with_context(|| format!("failed reading JSON file {}", path.display()))?;
    parse_json_value_strict(&raw).with_context(|| format!("strict JSON validation failed for {}", path.display()))
}

/// Serialize a JSON `Value` into canonical compact sorted-key UTF-8 JSON matching
/// `json.dumps(x, sort_keys=True, ensure_ascii=False, separators=(',', ':'), allow_nan=False)`.
pub fn canonical_json_string(value: &Value) -> Result<String> {
    let mut out = String::new();
    write_canonical_json(value, &mut out)?;
    Ok(out)
}

fn write_canonical_json(value: &Value, out: &mut String) -> Result<()> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = num.as_u64() {
                out.push_str(&u.to_string());
            } else if let Some(f) = num.as_f64() {
                if !f.is_finite() {
                    bail!("non-finite float cannot be canonically encoded");
                }
                let encoded = serde_json::to_string(num).context("failed encoding canonical JSON float")?;
                out.push_str(&encoded);
            } else {
                bail!("unsupported JSON number representation");
            }
        }
        Value::String(text) => {
            let encoded = serde_json::to_string(text).context("failed encoding canonical JSON string")?;
            out.push_str(&encoded);
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            out.push('{');
            for (idx, (k, v)) in sorted.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let key_encoded = serde_json::to_string(k).context("failed encoding canonical JSON key")?;
                out.push_str(&key_encoded);
                out.push(':');
                write_canonical_json(v, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// Compute canonical JSON SHA-256 lowercase hex digest of a `serde_json::Value`.
pub fn canonical_json_sha256(value: &Value) -> Result<String> {
    let encoded = canonical_json_string(value)?;
    Ok(sha256_hex(encoded.as_bytes()))
}

/// Serialize `value` to `serde_json::Value` and compute its canonical JSON SHA-256 hex digest.
pub fn canonical_serialize_sha256<T: Serialize>(value: &T) -> Result<String> {
    let json_val = serde_json::to_value(value).context("failed converting value to JSON for canonical digest")?;
    canonical_json_sha256(&json_val)
}

/// Compute lowercase hex HMAC-SHA256 over `payload` using `key`.
pub fn hmac_sha256_hex(key: &[u8], payload: &[u8]) -> Result<String> {
    if key.is_empty() {
        bail!("HMAC signing key must not be empty");
    }
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(key).context("invalid HMAC-SHA256 key")?;
    mac.update(payload);
    Ok(hex::encode(mac.finalize().into_bytes()))
}

/// Constant-time verification of a lowercase hex HMAC-SHA256 tag.
pub fn verify_hmac_sha256_hex(key: &[u8], payload: &[u8], expected_hex: &str) -> Result<bool> {
    if !is_lower_hex_64(expected_hex) {
        return Ok(false);
    }
    let computed = hmac_sha256_hex(key, payload)?;
    Ok(constant_time_eq::constant_time_eq(
        computed.as_bytes(),
        expected_hex.as_bytes(),
    ))
}

/// Ensure a directory exists with owner-only `0700` permissions on Unix.
pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("failed creating private directory {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
            .with_context(|| format!("failed setting 0700 on {}", dir.display()))?;
    }
    Ok(())
}

/// Atomically write raw bytes with `0600` permissions (Unix) and return their SHA-256 hex digest.
pub fn write_private_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_private_dir(parent)?;
    }
    let tmp_path = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut file =
        fs::File::create(&tmp_path).with_context(|| format!("failed creating temp file {}", tmp_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .with_context(|| format!("failed setting 0600 on {}", tmp_path.display()))?;
    }
    file.write_all(bytes)
        .with_context(|| format!("failed writing temp file {}", tmp_path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed syncing temp file {}", tmp_path.display()))?;
    fs::rename(&tmp_path, path).with_context(|| {
        format!(
            "failed atomically replacing {} with {}",
            path.display(),
            tmp_path.display()
        )
    })?;
    Ok(sha256_hex(bytes))
}

/// Atomically write pretty-formatted UTF-8 JSON with `0600` permissions and return file SHA-256.
pub fn write_private_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<String> {
    let mut bytes = serde_json::to_vec_pretty(value).context("failed serializing JSON artifact")?;
    bytes.push(b'\n');
    write_private_bytes_atomic(path, &bytes)
}
