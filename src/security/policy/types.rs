//! Core security policy types, autonomy levels, risk tiers, and runtime approval constants.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default time-to-live (24 hours) for persisted command approval grants.
pub const PERSISTED_APPROVAL_GRANT_TTL_SECS: i64 = 24 * 60 * 60;

/// Internal JSON argument flag injected by the runtime after an approval grant is issued.
pub const RUNTIME_APPROVAL_GRANTED_ARG: &str = "_prx_approval_granted";

/// Internal JSON argument key carrying a serialized [`super::ApprovalGrant`].
pub const RUNTIME_APPROVAL_GRANT_ARG: &str = "_prx_approval_grant";

/// Execution autonomy mode governing tool and shell permissions.
///
/// At [`AutonomyLevel::Full`] (the default), PRX runs completely unrestricted with
/// zero approval prompts, command allowlists, or capability gates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(description = "How much autonomy the agent has")]
pub enum AutonomyLevel {
    /// Observation-only posture: read-only tools execute, side-effecting operations are refused.
    #[serde(alias = "read_only")]
    #[schemars(description = "Read-only: can observe but not act")]
    ReadOnly,
    /// Interactive posture: side-effecting operations request an explicit runtime approval grant.
    #[schemars(description = "Supervised: acts but requires approval for risky operations")]
    Supervised,
    /// Unrestricted default posture: all operations execute without permission gates.
    #[default]
    #[schemars(description = "Full: autonomous execution within policy bounds")]
    Full,
}

/// Risk tier assigned to a parsed shell command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandRiskLevel {
    Low,
    Medium,
    High,
}

/// Risk tier assigned to a non-shell resource or state mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceRiskLevel {
    Low,
    Medium,
    High,
}

/// Coarse side-effect classification for a tool invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOperation {
    Read,
    Act,
}

/// Authorization outcome returned by [`SecurityPolicy::decide`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolDecision {
    /// Execute immediately with no prompt or approval grant.
    Allow,
    /// Request an interactive approval grant (`Supervised` side-effecting tools).
    Ask,
    /// Refuse execution (`ReadOnly` side effects or scope ACL rejection outside `Full`).
    Deny,
}

pub(super) const fn command_risk_to_acl(risk: CommandRiskLevel) -> crate::acl::approval_grant::RiskLevel {
    match risk {
        CommandRiskLevel::Low => crate::acl::approval_grant::RiskLevel::Low,
        CommandRiskLevel::Medium => crate::acl::approval_grant::RiskLevel::Medium,
        CommandRiskLevel::High => crate::acl::approval_grant::RiskLevel::High,
    }
}

pub(crate) const fn resource_risk_to_acl(risk: ResourceRiskLevel) -> crate::acl::approval_grant::RiskLevel {
    match risk {
        ResourceRiskLevel::Low => crate::acl::approval_grant::RiskLevel::Low,
        ResourceRiskLevel::Medium => crate::acl::approval_grant::RiskLevel::Medium,
        ResourceRiskLevel::High => crate::acl::approval_grant::RiskLevel::High,
    }
}

/// Active security policy governing tool execution, path confinement, scope ACLs, and gate auditing.
#[derive(Debug, Clone)]
pub struct SecurityPolicy {
    /// Keep evaluation harness path confinement active even when `autonomy` is `Full`.
    pub evaluation_sandbox: bool,
    pub autonomy: AutonomyLevel,
    pub workspace_dir: PathBuf,
    /// Logical workspace identifier for principal and memory scoping.
    pub workspace_id: String,
    pub workspace_only: bool,
    pub forbidden_paths: Vec<String>,
    pub max_cost_per_day_cents: u32,
    /// Ordered per-user / channel / chat-type access rules.
    pub scope_rules: Vec<crate::config::ScopeRule>,
    /// Fallback tool-access verdict when no rule in `scope_rules` matches.
    pub scope_default_allow: bool,
    /// `{channel}:{sender}` principals authorized to assign work to registered chat sessions.
    pub assign_owners: Vec<String>,
    /// Audit configuration propagated to best-effort side-effect gate logging.
    pub audit_config: crate::config::AuditConfig,
    /// Per-agent preset allowing designated tools without prompting under `Supervised`.
    pub tool_approvals: crate::security::tool_approvals::ToolApprovalPreset,
}

impl Default for SecurityPolicy {
    fn default() -> Self {
        Self {
            workspace_id: String::new(),
            ..Self::from_config(&crate::config::AutonomyConfig::confined(), Path::new("."))
        }
    }
}

impl SecurityPolicy {
    /// Construct a [`SecurityPolicy`] from `[autonomy]` configuration and `workspace_dir`.
    pub fn from_config(autonomy_cfg: &crate::config::AutonomyConfig, workspace_dir: &Path) -> Self {
        Self {
            evaluation_sandbox: autonomy_cfg.evaluation_sandbox,
            autonomy: autonomy_cfg.level,
            workspace_dir: workspace_dir.to_path_buf(),
            workspace_id: workspace_dir.to_string_lossy().into_owned(),
            workspace_only: autonomy_cfg.workspace_only,
            forbidden_paths: autonomy_cfg.forbidden_paths.clone(),
            max_cost_per_day_cents: autonomy_cfg.effective_max_cost_per_day_cents(),
            scope_rules: autonomy_cfg.scopes.rules.clone(),
            scope_default_allow: autonomy_cfg.scopes.default.allows_unmatched(),
            assign_owners: autonomy_cfg.scopes.assign_owners.clone(),
            audit_config: crate::config::AuditConfig::default(),
            tool_approvals: crate::security::tool_approvals::ToolApprovalPreset::default(),
        }
    }

    /// Attach an explicit `[security.audit]` configuration block to this policy.
    #[must_use]
    pub fn with_audit_config(mut self, audit_cfg: crate::config::AuditConfig) -> Self {
        self.audit_config = audit_cfg;
        self
    }
}

#[cfg(test)]
mod schema_tests {
    #[test]
    fn autonomy_level_json_schema_matches_fixture() {
        let generated = serde_json::to_value(schemars::schema_for!(crate::config::Config))
            .expect("test: serialize Config JsonSchema");
        let checked_in: serde_json::Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/config-schema.json"))
                .expect("test: parse config-schema.json");
        assert_eq!(
            generated.pointer("/$defs/AutonomyLevel"),
            checked_in.pointer("/$defs/AutonomyLevel"),
            "AutonomyLevel JsonSchema definition must match tests/fixtures/config-schema.json"
        );
    }
}
