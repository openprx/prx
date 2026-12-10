//! `ProxyConfigTool` implementation, risk classification, and conflict-retrying dispatch.

use super::schema::{
    ProxyEnvError, decode_nullable_url_field, decode_proxy_scope, decode_string_items, execution_contract,
    render_get_response, render_service_selectors_response,
};
use super::{StagedProxyMutation, commit_staged_proxy_mutation, reload_config_after_conflict};
use crate::config::manage::{ConfigChangeRisk, ConfigChangeSummary, ConfigTransactionError, ConfigTransactions};
use crate::config::{Config, ProxyScope, SharedConfig};
use crate::security::policy::{ApprovalGrant, ResourceRiskLevel};
use crate::security::{SecurityPolicy, SideEffectGate};
use crate::tools::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::util::MaybeSet;
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;

const TOOL_NAME: &str = "proxy_config";
const TOOL_DESCRIPTION: &str = "Manage PRX proxy settings (scope: prx | services): 'get' reads the effective settings, 'set' writes them, 'list_services' lists the routable service selectors; 'apply_env', 'clear_env' and scope 'environment' are refused (PRX never modifies the process environment)";
const TOOL_CATEGORIES: &[ToolCategory] = &[ToolCategory::System];

/// Runtime tool for inspecting and transactionally updating PRX proxy settings.
pub struct ProxyConfigTool {
    pub(super) shared_cfg: SharedConfig,
    policy: Arc<SecurityPolicy>,
}

impl ProxyConfigTool {
    /// Construct a `ProxyConfigTool` operating on `config` under `security`.
    #[must_use]
    pub const fn new(config: SharedConfig, security: Arc<SecurityPolicy>) -> Self {
        Self {
            shared_cfg: config,
            policy: security,
        }
    }

    pub(super) const fn refuse_env_action(action: &'static str) -> ProxyEnvError {
        ProxyEnvError::RuntimeMutationUnsupported { action }
    }

    pub(super) fn execution_schema(&self) -> &'static Arc<Value> {
        execution_contract()
    }

    fn ensure_writable(&self) -> Option<ToolResult> {
        if crate::tools::effective_autonomy::call_policy(&self.policy).can_act() {
            None
        } else {
            Some(failed_tool_result("Action blocked: autonomy is read-only"))
        }
    }

    fn check_resource_gate(
        &self,
        op_name: &str,
        risk_tier: ResourceRiskLevel,
        grant: Option<&ApprovalGrant>,
    ) -> Option<ToolResult> {
        let effective = crate::tools::effective_autonomy::call_policy(&self.policy);
        SideEffectGate::new(&effective)
            .authorize_resource_operation(TOOL_NAME, op_name, risk_tier, grant)
            .err()
            .map(failed_tool_result)
    }

    pub(super) fn stage_proxy_set(&self, args: &Value) -> anyhow::Result<StagedProxyMutation> {
        let desired_view = self.shared_cfg.desired();
        let baseline = desired_view.config.as_ref().clone();
        let base_revision = ConfigTransactions::base_revision(&desired_view);

        let mut candidate = baseline.clone();
        let mut next_proxy = candidate.proxy.clone();

        if let Some(raw_scope) = args.get("scope") {
            let scope_text = raw_scope
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("'scope' must be a string"))?;
            next_proxy.scope = decode_proxy_scope(scope_text)
                .ok_or_else(|| anyhow::anyhow!("Invalid scope '{scope_text}'. Use environment|prx|services"))?;
        }

        apply_optional_url(
            &mut next_proxy.http_proxy,
            decode_nullable_url_field(args, "http_proxy")?,
        );
        apply_optional_url(
            &mut next_proxy.https_proxy,
            decode_nullable_url_field(args, "https_proxy")?,
        );
        apply_optional_url(&mut next_proxy.all_proxy, decode_nullable_url_field(args, "all_proxy")?);

        if next_proxy.scope == ProxyScope::Environment {
            return Err(ProxyEnvError::EnvironmentScopeUnsupported.into());
        }

        if let Some(raw_no_proxy) = args.get("no_proxy") {
            next_proxy.no_proxy = decode_string_items(raw_no_proxy, "no_proxy")?;
        }
        if let Some(raw_services) = args.get("services") {
            next_proxy.services = decode_string_items(raw_services, "services")?;
        }

        next_proxy.no_proxy = next_proxy.normalized_no_proxy();
        next_proxy.services = next_proxy.normalized_services();
        next_proxy.validate()?;

        candidate.proxy = next_proxy;
        Ok(StagedProxyMutation {
            baseline,
            candidate,
            base_revision,
        })
    }

    pub(super) fn classify_set_risk(
        baseline: &Config,
        candidate: &Config,
    ) -> anyhow::Result<(ResourceRiskLevel, ConfigChangeSummary)> {
        let summary = ConfigChangeSummary::between(Some(baseline), candidate)?;
        let risk_tier = if summary.risk == ConfigChangeRisk::High {
            ResourceRiskLevel::High
        } else {
            ResourceRiskLevel::Medium
        };
        Ok((risk_tier, summary))
    }

    async fn execute_set_with_retry(&self, args: &Value, grant: Option<&ApprovalGrant>) -> anyhow::Result<ToolResult> {
        loop {
            let step = match self.stage_proxy_set(args).and_then(|staged| {
                Self::classify_set_risk(&staged.baseline, &staged.candidate).map(|classified| (staged, classified))
            }) {
                Ok((staged, (risk_tier, summary))) => {
                    if let Some(denial) = self.check_resource_gate("proxy_config:set", risk_tier, grant) {
                        return Ok(denial);
                    }
                    commit_staged_proxy_mutation(&self.shared_cfg, &staged, &summary).await
                }
                Err(err) => Err(err),
            };

            let is_conflict = step.as_ref().err().is_some_and(|err| {
                matches!(
                    err.downcast_ref::<ConfigTransactionError>(),
                    Some(ConfigTransactionError::Conflict(_))
                )
            });
            if !is_conflict {
                return step;
            }

            tracing::debug!("proxy_config set observed a concurrent configuration revision; reloading");
            reload_config_after_conflict(&self.shared_cfg).await?;
        }
    }
}

fn apply_optional_url(slot: &mut Option<String>, update: MaybeSet<String>) {
    match update {
        MaybeSet::Set(url) => *slot = Some(url),
        MaybeSet::Null => *slot = None,
        MaybeSet::Unset => {}
    }
}

fn failed_tool_result(message: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(message.into()),
    }
}

#[async_trait]
impl Tool for ProxyConfigTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        TOOL_DESCRIPTION
    }

    fn parameters_schema(&self) -> Value {
        crate::tools::schema::publish_flat_schema(self.execution_schema())
    }

    fn execution_parameters_schema(&self) -> Option<Arc<Value>> {
        Some(Arc::clone(self.execution_schema()))
    }

    async fn execute(&self, mut args: Value) -> anyhow::Result<ToolResult> {
        crate::tools::schema::validate_execution_contract(TOOL_NAME, self.execution_schema(), &mut args)?;
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("get")
            .to_ascii_lowercase();
        let grant = ApprovalGrant::from_runtime_args(TOOL_NAME, &args);

        let outcome = match action.as_str() {
            "get" => {
                if let Some(denial) =
                    self.check_resource_gate("proxy_config:show", ResourceRiskLevel::Low, grant.as_ref())
                {
                    return Ok(denial);
                }
                render_get_response(&self.shared_cfg)
            }
            "list_services" => render_service_selectors_response(),
            "set" => {
                if let Some(denial) = self.ensure_writable() {
                    return Ok(denial);
                }
                self.execute_set_with_retry(&args, grant.as_ref()).await
            }
            "apply_env" | "clear_env" => {
                if let Some(denial) = self.ensure_writable() {
                    return Ok(denial);
                }
                let (op_name, env_action) = if action == "apply_env" {
                    ("proxy_config:set", "apply_env")
                } else {
                    ("proxy_config:unset", "clear_env")
                };
                if let Some(denial) = self.check_resource_gate(op_name, ResourceRiskLevel::Medium, grant.as_ref()) {
                    return Ok(denial);
                }
                Err(Self::refuse_env_action(env_action).into())
            }
            other => anyhow::bail!("Unknown action '{other}'. Valid: get, set, list_services, apply_env, clear_env"),
        };

        match outcome {
            Ok(res) => Ok(res),
            Err(err) => Ok(failed_tool_result(err.to_string())),
        }
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Extended
    }

    fn categories(&self) -> &'static [ToolCategory] {
        TOOL_CATEGORIES
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
