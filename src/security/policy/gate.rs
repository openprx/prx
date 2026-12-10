//! Synchronous side-effect authorization gate (`SideEffectGate`) with audit emission.

use super::grants::{ApprovalGrant, GateDepthGuard, MAX_GATE_DEPTH, try_consume_v2_grant};
use super::types::{AutonomyLevel, CommandRiskLevel, ResourceRiskLevel, SecurityPolicy, ToolOperation};
use crate::security::audit::{SideEffectDecisionLog, record_side_effect_decision_best_effort};
use crate::security::redaction::redact_secrets;
use std::path::Path;

/// Synchronous execution gate enforcing [`SecurityPolicy`] autonomy rules, single-use
/// approval grant consumption, bounded re-entrancy, and best-effort compliance auditing.
#[derive(Debug, Clone, Copy)]
pub struct SideEffectGate<'a> {
    policy: &'a SecurityPolicy,
}

impl<'a> SideEffectGate<'a> {
    /// Wrap `policy` in a [`SideEffectGate`].
    #[must_use]
    pub const fn new(policy: &'a SecurityPolicy) -> Self {
        Self { policy }
    }

    /// Authorize `command` against the policy workspace root.
    pub fn authorize_command_execution(
        self,
        tool_name: &str,
        command: &str,
        grant: Option<&ApprovalGrant>,
    ) -> Result<CommandRiskLevel, String> {
        self.authorize_command_execution_at(None, tool_name, command, grant)
    }

    /// Authorize `command` against `execution_root` (defaulting to the workspace directory).
    pub fn authorize_command_execution_at(
        self,
        execution_root: Option<&Path>,
        tool_name: &str,
        command: &str,
        grant: Option<&ApprovalGrant>,
    ) -> Result<CommandRiskLevel, String> {
        self.evaluate_command_gate(None, execution_root, tool_name, command, grant)
    }

    /// Authorize `command` under an explicit per-call effective `level`.
    pub fn authorize_command_execution_at_level(
        self,
        level: AutonomyLevel,
        execution_root: Option<&Path>,
        tool_name: &str,
        command: &str,
        grant: Option<&ApprovalGrant>,
    ) -> Result<CommandRiskLevel, String> {
        self.evaluate_command_gate(Some(level), execution_root, tool_name, command, grant)
    }

    fn evaluate_command_gate(
        self,
        effective_level: Option<AutonomyLevel>,
        execution_root: Option<&Path>,
        tool_name: &str,
        command: &str,
        grant: Option<&ApprovalGrant>,
    ) -> Result<CommandRiskLevel, String> {
        let _reentrancy_guard = GateDepthGuard::enter();
        if GateDepthGuard::current_depth() > MAX_GATE_DEPTH {
            return Err(format!(
                "side-effect gate re-entrancy depth exceeded (max {MAX_GATE_DEPTH})"
            ));
        }

        let now_secs = chrono::Utc::now().timestamp();
        let graded_risk = self.policy.command_risk_level(command);
        let grant_valid = grant.is_some_and(|g| g.permits_command(tool_name, command, graded_risk, now_secs));

        let mut verdict =
            self.policy
                .validate_command_execution_at(effective_level, execution_root, command, grant_valid);

        if verdict.is_ok()
            && grant_valid
            && let Some((gid, budget)) = grant.and_then(ApprovalGrant::v2_single_use_key)
            && !try_consume_v2_grant(gid, budget)
        {
            verdict = Err("approval grant single-use exhausted (replay)".to_owned());
        }

        let risk_str = verdict.as_ref().map_or_else(
            |_| "unknown".to_owned(),
            |tier| format!("{tier:?}").to_ascii_lowercase(),
        );
        let specific_grant_err = match (&verdict, grant) {
            (Err(_), Some(g)) => g.command_deny_reason(tool_name, command, graded_risk, now_secs),
            _ => None,
        };
        let recorded_err = specific_grant_err
            .as_deref()
            .or_else(|| verdict.as_ref().err().map(String::as_str));

        record_side_effect_decision_best_effort(
            &self.policy.workspace_dir,
            &self.policy.audit_config,
            SideEffectDecisionLog {
                tool_name,
                operation_name: command,
                risk_level: &risk_str,
                approved: grant_valid,
                allowed: verdict.is_ok(),
                error: recorded_err,
                principal_id: grant.and_then(ApprovalGrant::audit_principal_id),
                grant_id: grant.and_then(ApprovalGrant::audit_grant_id),
            },
        );

        verdict
    }

    /// Authorize a non-shell resource mutation (`file_write`, `memory_store`, `message_send`, etc.).
    pub fn authorize_resource_operation(
        self,
        tool_name: &str,
        operation_name: &str,
        risk: ResourceRiskLevel,
        grant: Option<&ApprovalGrant>,
    ) -> Result<ResourceRiskLevel, String> {
        let _reentrancy_guard = GateDepthGuard::enter();
        if GateDepthGuard::current_depth() > MAX_GATE_DEPTH {
            return Err(format!(
                "side-effect gate re-entrancy depth exceeded (max {MAX_GATE_DEPTH})"
            ));
        }

        let now_secs = chrono::Utc::now().timestamp();
        let mut grant_valid = false;
        let mut verdict = self
            .policy
            .enforce_tool_operation(ToolOperation::Act, operation_name)
            .and_then(|()| {
                if self.policy.autonomy == AutonomyLevel::Supervised
                    && matches!(risk, ResourceRiskLevel::Medium | ResourceRiskLevel::High)
                {
                    grant_valid =
                        grant.is_some_and(|g| g.permits_resource_operation(tool_name, operation_name, risk, now_secs));
                    if !grant_valid {
                        return Err(format!(
                            "Resource operation requires runtime approval grant: {}",
                            redact_secrets(operation_name)
                        ));
                    }
                }
                Ok(risk)
            });

        if verdict.is_ok()
            && grant_valid
            && let Some((gid, budget)) = grant.and_then(ApprovalGrant::v2_single_use_key)
            && !try_consume_v2_grant(gid, budget)
        {
            verdict = Err("approval grant single-use exhausted (replay)".to_owned());
        }

        let risk_str = format!("{risk:?}").to_ascii_lowercase();
        let specific_grant_err = match (&verdict, grant) {
            (Err(_), Some(g)) => g.resource_deny_reason(tool_name, operation_name, risk, now_secs),
            _ => None,
        };
        let recorded_err = specific_grant_err
            .as_deref()
            .or_else(|| verdict.as_ref().err().map(String::as_str));

        record_side_effect_decision_best_effort(
            &self.policy.workspace_dir,
            &self.policy.audit_config,
            SideEffectDecisionLog {
                tool_name,
                operation_name,
                risk_level: &risk_str,
                approved: grant_valid,
                allowed: verdict.is_ok(),
                error: recorded_err,
                principal_id: grant.and_then(ApprovalGrant::audit_principal_id),
                grant_id: grant.and_then(ApprovalGrant::audit_grant_id),
            },
        );

        verdict
    }
}
