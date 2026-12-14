//! Strategy Version Handoff (`G0 -> G1`), Active Load Receipts, and Rollback (`PRX-09`).
//!
//! Pilots versioned lineage, bounded approval enforcement, active-load receipts,
//! and deterministic rollback for [`StrategyPilotComponent::RepairStrategySelector`].
//!
//! Persists state atomically (`0700` dir / `0600` files) under:
//! - `<workspace>/self/evolve/strategy_versions.json`
//! - `<workspace>/self/evolve/strategy_load_receipt.json`

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::security::redaction::redact_secrets;

const STRATEGY_REGISTRY_SCHEMA_VERSION: u32 = 1;
const MAX_VERSION_ID_CHARS: usize = 64;
const MAX_REASON_CHARS: usize = 320;
const MAX_FOCUS_ITEMS_LIMIT: usize = 16;
const DISABLED_VERSION_SENTINEL: &str = "disabled";
const BASELINE_VERSION_ID: &str = "G0";

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Component piloted by the versioned strategy registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyPilotComponent {
    /// Failure classifier and repair-strategy selector used during evolution ticks.
    RepairStrategySelector,
}

impl StrategyPilotComponent {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RepairStrategySelector => "repair_strategy_selector",
        }
    }
}

/// Lifecycle status of a registered strategy generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyVersionStatus {
    Staged,
    Approved,
    Active,
    RolledBack,
    Disabled,
}

impl StrategyVersionStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Staged => "staged",
            Self::Approved => "approved",
            Self::Active => "active",
            Self::RolledBack => "rolled_back",
            Self::Disabled => "disabled",
        }
    }
}

/// Concrete pilot rules for the failure classifier and repair-strategy selector.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairStrategyConfig {
    /// Deterministic failure-category weights (higher weight = higher priority).
    pub classification_weights: BTreeMap<String, u32>,
    /// Priority order of diagnostic hints inspected before selecting a repair action.
    pub diagnostic_hint_priority: Vec<String>,
    /// Preferred retry and repair focus ordering.
    pub retry_focus_order: Vec<String>,
    /// Maximum number of ranked repair focus categories returned per tick.
    pub max_focus_items: usize,
    /// Whether to prefer minimal localized diffs over broad refactors.
    pub prefer_minimal_patch: bool,
}

impl Default for RepairStrategyConfig {
    fn default() -> Self {
        let mut classification_weights = BTreeMap::new();
        classification_weights.insert("compilation".to_string(), 100);
        classification_weights.insert("test_regression".to_string(), 90);
        classification_weights.insert("timeout".to_string(), 75);
        classification_weights.insert("tool_error".to_string(), 65);
        classification_weights.insert("config_drift".to_string(), 50);

        Self {
            classification_weights,
            diagnostic_hint_priority: vec![
                "failing_case_stderr".to_string(),
                "negative_ledger_pattern".to_string(),
                "recent_diff_hunk".to_string(),
                "workspace_env".to_string(),
            ],
            retry_focus_order: vec![
                "benchmark_regression".to_string(),
                "recurring_failure".to_string(),
                "lint_and_typecheck".to_string(),
                "sandbox_refine".to_string(),
            ],
            max_focus_items: 3,
            prefer_minimal_patch: true,
        }
    }
}

impl RepairStrategyConfig {
    /// Validate selector rule invariants before persisting or applying.
    pub fn validate(&self) -> Result<()> {
        if self.classification_weights.is_empty() {
            bail!("repair strategy rules must define at least one classification weight");
        }
        for (category, weight) in &self.classification_weights {
            if category.trim().is_empty() {
                bail!("repair strategy classification category name must not be empty");
            }
            if *weight == 0 {
                bail!("repair strategy weight for `{category}` must be greater than zero");
            }
        }
        if self.diagnostic_hint_priority.is_empty()
            || self.diagnostic_hint_priority.iter().any(|hint| hint.trim().is_empty())
        {
            bail!("repair strategy diagnostic_hint_priority must contain non-empty entries");
        }
        if self.retry_focus_order.is_empty() || self.retry_focus_order.iter().any(|step| step.trim().is_empty()) {
            bail!("repair strategy retry_focus_order must contain non-empty entries");
        }
        if self.max_focus_items == 0 || self.max_focus_items > MAX_FOCUS_ITEMS_LIMIT {
            bail!(
                "repair strategy max_focus_items must be within 1..={MAX_FOCUS_ITEMS_LIMIT}, got {}",
                self.max_focus_items
            );
        }
        Ok(())
    }

    /// Compute the deterministic SHA-256 hex digest of this strategy configuration.
    pub fn canonical_digest_sha256(&self) -> Result<String> {
        let canonical = serde_json::to_vec(self).context("failed serializing RepairStrategyConfig for digest")?;
        let mut hasher = Sha256::new();
        hasher.update(b"prx.strategy.repair_selector.v1\n");
        hasher.update(&canonical);
        Ok(hex::encode(hasher.finalize()))
    }

    /// Classify a failure summary or trace using weighted category signals.
    #[must_use]
    pub fn classify_failure(&self, trace: &str) -> String {
        let lower = trace.to_ascii_lowercase();
        let mut best: Option<(&str, u32)> = None;

        for (category, &weight) in &self.classification_weights {
            if category_matches_trace(category, &lower) {
                let replace = match best {
                    None => true,
                    Some((best_cat, best_weight)) => {
                        weight > best_weight || (weight == best_weight && category.as_str() < best_cat)
                    }
                };
                if replace {
                    best = Some((category.as_str(), weight));
                }
            }
        }

        best.map_or_else(|| "unclassified".to_string(), |(category, _)| category.to_string())
    }

    /// Rank distinct observed failure categories according to strategy weights and focus order.
    #[must_use]
    pub fn rank_repair_focus(&self, observed_categories: &[String]) -> Vec<String> {
        let mut unique: Vec<String> = Vec::new();
        for category in observed_categories {
            if !category.trim().is_empty() && !unique.contains(category) {
                unique.push(category.clone());
            }
        }

        unique.sort_by(|a, b| {
            let weight_a = self.classification_weights.get(a).copied().unwrap_or(0);
            let weight_b = self.classification_weights.get(b).copied().unwrap_or(0);
            let order_a = self
                .retry_focus_order
                .iter()
                .position(|item| item == a)
                .unwrap_or(usize::MAX);
            let order_b = self
                .retry_focus_order
                .iter()
                .position(|item| item == b)
                .unwrap_or(usize::MAX);

            weight_b
                .cmp(&weight_a)
                .then_with(|| order_a.cmp(&order_b))
                .then_with(|| a.cmp(b))
        });

        unique.truncate(self.max_focus_items.clamp(1, MAX_FOCUS_ITEMS_LIMIT));
        unique
    }

    /// Return the configured diagnostic hints in priority order.
    #[must_use]
    pub fn diagnostic_hints(&self) -> &[String] {
        &self.diagnostic_hint_priority
    }
}

fn category_matches_trace(category: &str, lower_trace: &str) -> bool {
    match category {
        "compilation" => {
            lower_trace.contains("compile")
                || lower_trace.contains("rustc")
                || lower_trace.contains("cargo check")
                || lower_trace.contains("exit code 101")
                || lower_trace.contains("syntax error")
                || lower_trace.contains("type mismatch")
        }
        "test_regression" => {
            lower_trace.contains("regression")
                || lower_trace.contains("assert")
                || lower_trace.contains("test failed")
                || lower_trace.contains("benchmark")
                || lower_trace.contains("case-")
        }
        "timeout" => {
            lower_trace.contains("timeout") || lower_trace.contains("timed out") || lower_trace.contains("deadline")
        }
        "tool_error" => {
            lower_trace.contains("tool")
                || lower_trace.contains("shell")
                || lower_trace.contains("exit code")
                || lower_trace.contains("command failed")
        }
        "config_drift" => {
            lower_trace.contains("config") || lower_trace.contains("schema") || lower_trace.contains("permission")
        }
        other => lower_trace.contains(&other.to_ascii_lowercase()),
    }
}

/// Bounded approval record authorizing activation of a specific strategy digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyApprovalRecord {
    pub approval_id: String,
    pub approved_by: String,
    pub approved_at: String,
    pub expires_at: String,
    pub approved_digest_sha256: String,
}

/// Versioned generation record persisted inside `self/evolve/strategy_versions.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyGenerationRecord {
    pub version_id: String,
    pub parent_version_id: Option<String>,
    pub strategy_digest_sha256: String,
    pub run_id: String,
    pub status: StrategyVersionStatus,
    pub approval: Option<StrategyApprovalRecord>,
    pub rules: RepairStrategyConfig,
}

impl StrategyGenerationRecord {
    /// Construct a staged generation record with its canonical SHA-256 digest populated.
    pub fn new(
        version_id: impl Into<String>,
        parent_version_id: Option<String>,
        run_id: impl Into<String>,
        rules: RepairStrategyConfig,
    ) -> Result<Self> {
        rules.validate()?;
        let strategy_digest_sha256 = rules.canonical_digest_sha256()?;
        Ok(Self {
            version_id: version_id.into(),
            parent_version_id,
            strategy_digest_sha256,
            run_id: run_id.into(),
            status: StrategyVersionStatus::Staged,
            approval: None,
            rules,
        })
    }
}

/// Receipt proving which strategy version and digest a process actually loaded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyLoadReceipt {
    pub loaded_version_id: String,
    pub parent_version_id: Option<String>,
    pub strategy_digest_sha256: String,
    pub run_id: String,
    pub process_pid: u32,
    pub loaded_at: String,
    pub enabled: bool,
}

/// Result returned by [`load_active_strategy_with_receipt`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedStrategy {
    pub receipt: StrategyLoadReceipt,
    pub rules: Option<RepairStrategyConfig>,
}

/// Result returned by [`rollback_strategy_version`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyRollbackOutcome {
    pub rolled_back_version_id: String,
    pub restored_version_id: Option<String>,
    pub enabled: bool,
    pub reason: String,
    pub run_id: String,
    pub receipt: StrategyLoadReceipt,
}

/// Append-only audit entry stored inside `StrategyVersionRegistry`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyAuditEvent {
    pub event_id: String,
    pub timestamp: String,
    pub action: String,
    pub version_id: String,
    pub from_version_id: Option<String>,
    pub run_id: String,
    pub reason: Option<String>,
    pub strategy_digest_sha256: String,
}

/// Atomic registry file persisted at `<workspace>/self/evolve/strategy_versions.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyVersionRegistry {
    pub schema_version: u32,
    pub component: StrategyPilotComponent,
    pub enabled: bool,
    pub active_version_id: Option<String>,
    pub previous_active_version_id: Option<String>,
    pub versions: BTreeMap<String, StrategyGenerationRecord>,
    pub audit_log: Vec<StrategyAuditEvent>,
}

/// Compact per-version summary exposed by CLI status inspection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyVersionSummary {
    pub version_id: String,
    pub parent_version_id: Option<String>,
    pub status: StrategyVersionStatus,
    pub strategy_digest_sha256: String,
    pub run_id: String,
    pub approved_by: Option<String>,
    pub approval_expires_at: Option<String>,
}

/// Read-only inspection snapshot for `prx evolution strategy-status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyStatusSnapshot {
    pub initialized: bool,
    pub component: StrategyPilotComponent,
    pub enabled: bool,
    pub active_version_id: Option<String>,
    pub previous_active_version_id: Option<String>,
    pub versions: Vec<StrategyVersionSummary>,
    pub last_load_receipt: Option<StrategyLoadReceipt>,
    pub recent_audit_events: Vec<StrategyAuditEvent>,
}

/// Path to the persisted strategy version registry (`self/evolve/strategy_versions.json`).
#[must_use]
pub fn strategy_versions_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir.join("self").join("evolve").join("strategy_versions.json")
}

/// Path to the persisted active strategy load receipt (`self/evolve/strategy_load_receipt.json`).
#[must_use]
pub fn strategy_load_receipt_path(workspace_dir: &Path) -> PathBuf {
    workspace_dir
        .join("self")
        .join("evolve")
        .join("strategy_load_receipt.json")
}

/// Stage a candidate strategy generation (e.g., `G1` linked to `parent_version_id = Some("G0")`)
/// without changing the currently active generation.
pub fn stage_strategy_version(
    workspace_dir: &Path,
    mut record: StrategyGenerationRecord,
) -> Result<StrategyGenerationRecord> {
    validate_version_id(&record.version_id)?;
    validate_non_empty_field("run_id", &record.run_id)?;
    record.rules.validate()?;

    let computed_digest = record.rules.canonical_digest_sha256()?;
    if record.strategy_digest_sha256 != computed_digest {
        bail!(
            "strategy digest mismatch while staging `{}`: provided `{}`, computed `{}`",
            record.version_id,
            record.strategy_digest_sha256,
            computed_digest
        );
    }

    let mut registry = match read_strategy_registry(workspace_dir)? {
        Some(existing) => existing,
        None => {
            let mut empty = empty_registry();
            if record.parent_version_id.as_deref() == Some(BASELINE_VERSION_ID) {
                bootstrap_baseline_into_registry(&mut empty, "bootstrap-g0")?;
            }
            empty
        }
    };

    if registry.versions.contains_key(&record.version_id) {
        bail!("strategy version `{}` is already registered", record.version_id);
    }

    if let Some(ref parent_id) = record.parent_version_id {
        validate_version_id(parent_id)?;
        if !registry.versions.contains_key(parent_id) {
            bail!(
                "cannot stage `{}`: parent strategy version `{parent_id}` does not exist",
                record.version_id
            );
        }
    }

    record.status = StrategyVersionStatus::Staged;
    record.approval = None;

    let audit = make_audit_event(
        "stage",
        &record.version_id,
        record.parent_version_id.clone(),
        &record.run_id,
        None,
        &record.strategy_digest_sha256,
    );
    registry.versions.insert(record.version_id.clone(), record.clone());
    registry.audit_log.push(audit);

    persist_strategy_registry(workspace_dir, &registry)?;
    Ok(record)
}

/// Record a bounded, digest-matched approval for a staged strategy generation.
/// Does not activate the version or alter the currently active generation.
pub fn approve_strategy_version(
    workspace_dir: &Path,
    version_id: &str,
    approval: StrategyApprovalRecord,
) -> Result<StrategyGenerationRecord> {
    validate_version_id(version_id)?;
    validate_non_empty_field("approval_id", &approval.approval_id)?;
    validate_non_empty_field("approved_by", &approval.approved_by)?;

    let approved_at = parse_rfc3339_utc("approved_at", &approval.approved_at)?;
    let expires_at = parse_rfc3339_utc("expires_at", &approval.expires_at)?;
    if expires_at < approved_at {
        bail!(
            "approval `{}` has expires_at ({}) earlier than approved_at ({})",
            approval.approval_id,
            approval.expires_at,
            approval.approved_at
        );
    }

    let mut registry = load_required_registry(workspace_dir)?;
    let updated = {
        let record = registry
            .versions
            .get_mut(version_id)
            .with_context(|| format!("strategy version `{version_id}` not found"))?;

        match record.status {
            StrategyVersionStatus::Staged | StrategyVersionStatus::Approved => {}
            other => {
                bail!(
                    "strategy version `{version_id}` cannot be approved from status `{}`",
                    other.as_str()
                );
            }
        }

        verify_record_integrity(record)?;
        if approval.approved_digest_sha256 != record.strategy_digest_sha256 {
            bail!(
                "approval digest mismatch for `{version_id}`: approval `{}` != record `{}`",
                approval.approved_digest_sha256,
                record.strategy_digest_sha256
            );
        }

        record.approval = Some(approval);
        record.status = StrategyVersionStatus::Approved;
        record.clone()
    };

    registry.audit_log.push(make_audit_event(
        "approve",
        &updated.version_id,
        updated.parent_version_id.clone(),
        &updated.run_id,
        updated
            .approval
            .as_ref()
            .map(|a| format!("approved_by={} approval_id={}", a.approved_by, a.approval_id)),
        &updated.strategy_digest_sha256,
    ));

    persist_strategy_registry(workspace_dir, &registry)?;
    Ok(updated)
}

/// Activate an approved strategy generation after verifying non-expired approval,
/// digest integrity, and non-duplicate activation.
pub fn activate_strategy_version(
    workspace_dir: &Path,
    version_id: &str,
    now: DateTime<Utc>,
) -> Result<StrategyGenerationRecord> {
    validate_version_id(version_id)?;
    let mut registry = load_required_registry(workspace_dir)?;

    if registry.active_version_id.as_deref() == Some(version_id) {
        bail!("strategy version `{version_id}` is already active; duplicate activation rejected");
    }

    let candidate_digest = {
        let record = registry
            .versions
            .get(version_id)
            .with_context(|| format!("strategy version `{version_id}` not found"))?;

        if record.status == StrategyVersionStatus::Active {
            bail!("strategy version `{version_id}` is already active; duplicate activation rejected");
        }
        if record.status != StrategyVersionStatus::Approved {
            bail!(
                "strategy version `{version_id}` must be approved before activation (current status: `{}`)",
                record.status.as_str()
            );
        }

        verify_record_integrity(record)?;

        let approval = record
            .approval
            .as_ref()
            .with_context(|| format!("strategy version `{version_id}` has no approval record"))?;

        let approved_at = parse_rfc3339_utc("approved_at", &approval.approved_at)?;
        let expires_at = parse_rfc3339_utc("expires_at", &approval.expires_at)?;
        if expires_at < approved_at {
            bail!(
                "approval `{}` for `{version_id}` has invalid window (expires_at < approved_at)",
                approval.approval_id
            );
        }
        if now > expires_at {
            bail!(
                "approval `{}` for strategy version `{version_id}` expired at {} (now: {})",
                approval.approval_id,
                approval.expires_at,
                now.to_rfc3339()
            );
        }
        if approval.approved_digest_sha256 != record.strategy_digest_sha256 {
            bail!(
                "approval digest mismatch during activation of `{version_id}`: approval `{}` != record `{}`",
                approval.approved_digest_sha256,
                record.strategy_digest_sha256
            );
        }

        record.strategy_digest_sha256.clone()
    };

    let previous_active = registry.active_version_id.clone();
    if let Some(ref prev_id) = previous_active
        && let Some(prev_rec) = registry.versions.get_mut(prev_id)
        && prev_rec.status == StrategyVersionStatus::Active
    {
        prev_rec.status = StrategyVersionStatus::Approved;
    }

    let activated = {
        let record = registry
            .versions
            .get_mut(version_id)
            .with_context(|| format!("strategy version `{version_id}` missing during activation"))?;
        record.status = StrategyVersionStatus::Active;
        record.clone()
    };

    registry.previous_active_version_id = previous_active.clone();
    registry.active_version_id = Some(version_id.to_string());
    registry.enabled = true;
    registry.audit_log.push(make_audit_event(
        "activate",
        &activated.version_id,
        previous_active,
        &activated.run_id,
        activated
            .approval
            .as_ref()
            .map(|a| format!("approval_id={}", a.approval_id)),
        &candidate_digest,
    ));

    persist_strategy_registry(workspace_dir, &registry)?;
    Ok(activated)
}

/// Load the currently active strategy configuration and atomically persist a
/// [`StrategyLoadReceipt`] proving which version, digest, run, and PID loaded it.
///
/// Bootstraps baseline `G0` automatically on a fresh workspace with no registry file.
/// If the component was cleanly rolled back to `Disabled`, keeps it disabled and
/// writes a disabled receipt (`enabled = false`).
pub fn load_active_strategy_with_receipt(workspace_dir: &Path, run_id: &str) -> Result<LoadedStrategy> {
    validate_non_empty_field("run_id", run_id)?;

    let registry = match read_strategy_registry(workspace_dir)? {
        Some(existing) => existing,
        None => {
            let mut fresh = empty_registry();
            bootstrap_baseline_into_registry(&mut fresh, run_id)?;
            persist_strategy_registry(workspace_dir, &fresh)?;
            fresh
        }
    };

    if !registry.enabled || registry.active_version_id.is_none() {
        let receipt = StrategyLoadReceipt {
            loaded_version_id: DISABLED_VERSION_SENTINEL.to_string(),
            parent_version_id: None,
            strategy_digest_sha256: String::new(),
            run_id: run_id.to_string(),
            process_pid: std::process::id(),
            loaded_at: Utc::now().to_rfc3339(),
            enabled: false,
        };
        persist_load_receipt(workspace_dir, &receipt)?;
        return Ok(LoadedStrategy { receipt, rules: None });
    }

    let active_id = registry
        .active_version_id
        .as_deref()
        .context("enabled strategy registry missing active_version_id")?;
    let record = registry
        .versions
        .get(active_id)
        .with_context(|| format!("active strategy version `{active_id}` missing from registry"))?;
    if record.status != StrategyVersionStatus::Active {
        bail!(
            "active strategy version `{active_id}` has inconsistent status `{}`",
            record.status.as_str()
        );
    }
    verify_record_integrity(record)?;

    let receipt = StrategyLoadReceipt {
        loaded_version_id: record.version_id.clone(),
        parent_version_id: record.parent_version_id.clone(),
        strategy_digest_sha256: record.strategy_digest_sha256.clone(),
        run_id: run_id.to_string(),
        process_pid: std::process::id(),
        loaded_at: Utc::now().to_rfc3339(),
        enabled: true,
    };
    persist_load_receipt(workspace_dir, &receipt)?;

    Ok(LoadedStrategy {
        receipt,
        rules: Some(record.rules.clone()),
    })
}

/// Roll back the active strategy version to its predecessor (`previous_active_version_id`
/// or `parent_version_id`), or cleanly disable the component when no prior version exists.
pub fn rollback_strategy_version(workspace_dir: &Path, reason: &str, run_id: &str) -> Result<StrategyRollbackOutcome> {
    validate_non_empty_field("reason", reason)?;
    validate_non_empty_field("run_id", run_id)?;
    let clean_reason = sanitize_reason(reason);

    let mut registry = load_required_registry(workspace_dir)?;
    let current_id = registry
        .active_version_id
        .clone()
        .context("no active strategy version to roll back")?;

    let (current_parent_id, current_digest) = {
        let current = registry
            .versions
            .get(&current_id)
            .with_context(|| format!("active strategy version `{current_id}` missing from registry"))?;
        (
            current.parent_version_id.clone(),
            current.strategy_digest_sha256.clone(),
        )
    };

    let target_id = registry.previous_active_version_id.clone().or(current_parent_id);

    if let Some(restored_id) = target_id {
        if restored_id == current_id {
            bail!("strategy rollback target `{restored_id}` equals current active version `{current_id}`");
        }
        let (restored_parent, restored_digest) = {
            let target = registry
                .versions
                .get(&restored_id)
                .with_context(|| format!("rollback target strategy version `{restored_id}` missing from registry"))?;
            verify_record_integrity(target)?;
            (target.parent_version_id.clone(), target.strategy_digest_sha256.clone())
        };

        if let Some(current) = registry.versions.get_mut(&current_id) {
            current.status = StrategyVersionStatus::RolledBack;
        }
        if let Some(target) = registry.versions.get_mut(&restored_id) {
            target.status = StrategyVersionStatus::Active;
        }

        registry.active_version_id = Some(restored_id.clone());
        registry.previous_active_version_id = restored_parent;
        registry.enabled = true;
        registry.audit_log.push(make_audit_event(
            "rollback",
            &restored_id,
            Some(current_id.clone()),
            run_id,
            Some(clean_reason.clone()),
            &restored_digest,
        ));
        persist_strategy_registry(workspace_dir, &registry)?;

        let loaded = load_active_strategy_with_receipt(workspace_dir, run_id)?;
        Ok(StrategyRollbackOutcome {
            rolled_back_version_id: current_id,
            restored_version_id: Some(restored_id),
            enabled: true,
            reason: clean_reason,
            run_id: run_id.to_string(),
            receipt: loaded.receipt,
        })
    } else {
        // First release with no prior version: disable cleanly rather than leaving broken state active.
        if let Some(current) = registry.versions.get_mut(&current_id) {
            current.status = StrategyVersionStatus::Disabled;
        }
        registry.active_version_id = None;
        registry.previous_active_version_id = None;
        registry.enabled = false;
        registry.audit_log.push(make_audit_event(
            "disable",
            &current_id,
            Some(current_id.clone()),
            run_id,
            Some(clean_reason.clone()),
            &current_digest,
        ));
        persist_strategy_registry(workspace_dir, &registry)?;

        let loaded = load_active_strategy_with_receipt(workspace_dir, run_id)?;
        Ok(StrategyRollbackOutcome {
            rolled_back_version_id: current_id,
            restored_version_id: None,
            enabled: false,
            reason: clean_reason,
            run_id: run_id.to_string(),
            receipt: loaded.receipt,
        })
    }
}

/// Read the strategy version registry without mutating disk.
pub fn read_strategy_registry(workspace_dir: &Path) -> Result<Option<StrategyVersionRegistry>> {
    let path = strategy_versions_path(workspace_dir);
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path).with_context(|| format!("failed reading {}", path.display()))?;
    let registry: StrategyVersionRegistry =
        serde_json::from_str(&raw).with_context(|| format!("failed parsing {}", path.display()))?;
    if registry.schema_version != STRATEGY_REGISTRY_SCHEMA_VERSION {
        bail!(
            "unsupported strategy registry schema_version {} in {}",
            registry.schema_version,
            path.display()
        );
    }
    Ok(Some(registry))
}

/// Read the latest persisted [`StrategyLoadReceipt`] without mutating disk.
pub fn read_strategy_load_receipt(workspace_dir: &Path) -> Result<Option<StrategyLoadReceipt>> {
    let path = strategy_load_receipt_path(workspace_dir);
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path).with_context(|| format!("failed reading {}", path.display()))?;
    let receipt: StrategyLoadReceipt =
        serde_json::from_str(&raw).with_context(|| format!("failed parsing {}", path.display()))?;
    Ok(Some(receipt))
}

/// Build a read-only inspection snapshot of the strategy registry, lineage, and load receipt.
pub fn strategy_status_snapshot(workspace_dir: &Path) -> Result<StrategyStatusSnapshot> {
    let registry = read_strategy_registry(workspace_dir)?;
    let last_load_receipt = read_strategy_load_receipt(workspace_dir)?;

    let Some(reg) = registry else {
        return Ok(StrategyStatusSnapshot {
            initialized: false,
            component: StrategyPilotComponent::RepairStrategySelector,
            enabled: false,
            active_version_id: None,
            previous_active_version_id: None,
            versions: Vec::new(),
            last_load_receipt,
            recent_audit_events: Vec::new(),
        });
    };

    let versions = reg
        .versions
        .values()
        .map(|rec| StrategyVersionSummary {
            version_id: rec.version_id.clone(),
            parent_version_id: rec.parent_version_id.clone(),
            status: rec.status,
            strategy_digest_sha256: rec.strategy_digest_sha256.clone(),
            run_id: rec.run_id.clone(),
            approved_by: rec.approval.as_ref().map(|a| a.approved_by.clone()),
            approval_expires_at: rec.approval.as_ref().map(|a| a.expires_at.clone()),
        })
        .collect();

    let audit_len = reg.audit_log.len();
    let tail_start = audit_len.saturating_sub(10);
    let recent_audit_events = reg.audit_log.iter().skip(tail_start).cloned().collect();

    Ok(StrategyStatusSnapshot {
        initialized: true,
        component: reg.component,
        enabled: reg.enabled,
        active_version_id: reg.active_version_id,
        previous_active_version_id: reg.previous_active_version_id,
        versions,
        last_load_receipt,
        recent_audit_events,
    })
}

const fn empty_registry() -> StrategyVersionRegistry {
    StrategyVersionRegistry {
        schema_version: STRATEGY_REGISTRY_SCHEMA_VERSION,
        component: StrategyPilotComponent::RepairStrategySelector,
        enabled: false,
        active_version_id: None,
        previous_active_version_id: None,
        versions: BTreeMap::new(),
        audit_log: Vec::new(),
    }
}

fn bootstrap_baseline_into_registry(registry: &mut StrategyVersionRegistry, run_id: &str) -> Result<()> {
    let rules = RepairStrategyConfig::default();
    let digest = rules.canonical_digest_sha256()?;
    let g0 = StrategyGenerationRecord {
        version_id: BASELINE_VERSION_ID.to_string(),
        parent_version_id: None,
        strategy_digest_sha256: digest.clone(),
        run_id: run_id.to_string(),
        status: StrategyVersionStatus::Active,
        approval: None,
        rules,
    };
    registry.versions.insert(g0.version_id.clone(), g0);
    registry.active_version_id = Some(BASELINE_VERSION_ID.to_string());
    registry.previous_active_version_id = None;
    registry.enabled = true;
    registry.audit_log.push(make_audit_event(
        "bootstrap",
        BASELINE_VERSION_ID,
        None,
        run_id,
        Some("initial baseline strategy".to_string()),
        &digest,
    ));
    Ok(())
}

fn load_required_registry(workspace_dir: &Path) -> Result<StrategyVersionRegistry> {
    read_strategy_registry(workspace_dir)?.with_context(|| {
        format!(
            "strategy registry not found at {}",
            strategy_versions_path(workspace_dir).display()
        )
    })
}

fn verify_record_integrity(record: &StrategyGenerationRecord) -> Result<()> {
    record.rules.validate()?;
    let computed = record.rules.canonical_digest_sha256()?;
    if record.strategy_digest_sha256 != computed {
        bail!(
            "strategy integrity check failed for `{}`: stored digest `{}` != computed `{}`",
            record.version_id,
            record.strategy_digest_sha256,
            computed
        );
    }
    Ok(())
}

fn validate_version_id(version_id: &str) -> Result<()> {
    let trimmed = version_id.trim();
    if trimmed.is_empty() || trimmed != version_id {
        bail!("strategy version_id must be non-empty without leading/trailing whitespace");
    }
    if version_id.len() > MAX_VERSION_ID_CHARS {
        bail!("strategy version_id `{version_id}` exceeds max length {MAX_VERSION_ID_CHARS}");
    }
    if version_id.eq_ignore_ascii_case(DISABLED_VERSION_SENTINEL) {
        bail!("strategy version_id `{DISABLED_VERSION_SENTINEL}` is reserved");
    }
    if !version_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        bail!("strategy version_id `{version_id}` contains invalid characters (allowed: [A-Za-z0-9._-])");
    }
    Ok(())
}

fn validate_non_empty_field(name: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        bail!("strategy field `{name}` must not be empty");
    }
    Ok(())
}

fn parse_rfc3339_utc(field: &str, raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .with_context(|| format!("invalid RFC3339 timestamp for `{field}`: `{raw}`"))
        .map(|dt| dt.with_timezone(&Utc))
}

fn sanitize_reason(raw: &str) -> String {
    redact_secrets(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_REASON_CHARS)
        .collect()
}

fn make_audit_event(
    action: &str,
    version_id: &str,
    from_version_id: Option<String>,
    run_id: &str,
    reason: Option<String>,
    strategy_digest_sha256: &str,
) -> StrategyAuditEvent {
    StrategyAuditEvent {
        event_id: format!("st-{}", Uuid::new_v4().simple()),
        timestamp: Utc::now().to_rfc3339(),
        action: action.to_string(),
        version_id: version_id.to_string(),
        from_version_id,
        run_id: run_id.to_string(),
        reason,
        strategy_digest_sha256: strategy_digest_sha256.to_string(),
    }
}

fn persist_strategy_registry(workspace_dir: &Path, registry: &StrategyVersionRegistry) -> Result<()> {
    let path = strategy_versions_path(workspace_dir);
    let mut pretty = serde_json::to_vec_pretty(registry).context("failed serializing strategy_versions.json")?;
    pretty.push(b'\n');
    write_private_evolve_file(workspace_dir, &path, &pretty)
}

fn persist_load_receipt(workspace_dir: &Path, receipt: &StrategyLoadReceipt) -> Result<()> {
    let path = strategy_load_receipt_path(workspace_dir);
    let mut pretty = serde_json::to_vec_pretty(receipt).context("failed serializing strategy_load_receipt.json")?;
    pretty.push(b'\n');
    write_private_evolve_file(workspace_dir, &path, &pretty)
}

fn write_private_evolve_file(workspace_dir: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let self_dir = workspace_dir.join("self");
    crate::util::create_private_dir_all(&self_dir)
        .with_context(|| format!("failed creating private directory {}", self_dir.display()))?;
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }

    let tmp_path = path.with_extension(format!("tmp-{}", Uuid::new_v4().simple()));
    let write_res = (|| -> Result<()> {
        let mut file =
            fs::File::create(&tmp_path).with_context(|| format!("failed creating {}", tmp_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(PRIVATE_FILE_MODE))
                .with_context(|| format!("failed setting 0600 on {}", tmp_path.display()))?;
        }
        file.write_all(bytes)
            .with_context(|| format!("failed writing {}", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed syncing {}", tmp_path.display()))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "failed atomically replacing {} with {}",
                path.display(),
                tmp_path.display()
            )
        });
    }
    Ok(())
}

fn ensure_private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("failed creating {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(PRIVATE_DIR_MODE))
            .with_context(|| format!("failed setting 0700 on {}", path.display()))?;
    }
    Ok(())
}
