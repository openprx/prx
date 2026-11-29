use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::config::manage::{
    ApplyOptions, ConfigActor, ConfigChange, ConfigChangeRisk, ConfigChangeSummary, ConfigTransactionError,
    ConfigTransactions,
};
use crate::config::{Config, ConfigReloadTrigger, ProxyConfig, ProxyScope, SharedConfig, runtime_proxy_config};
use crate::security::SecurityPolicy;
use crate::security::SideEffectGate;
use crate::security::policy::{ApprovalGrant, ResourceRiskLevel};
use crate::util::MaybeSet;
use anyhow::Context;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::fs;
use std::sync::Arc;

/// A `set` built from one desired-configuration snapshot: the snapshot, the
/// configuration the change produces, and the snapshot's revision.
struct PreparedSet {
    current: Config,
    updated: Config,
    revision: Option<String>,
}

/// Why a `proxy_config` request that depended on writing the process
/// environment is refused. Mutating the environment of a running
/// multi-threaded process is undefined behaviour (other threads read it
/// through `getenv`), so no agent action does it; the proxy is activated
/// through the configuration instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProxyEnvError {
    #[error(
        "'{action}' is not supported: PRX does not modify the process environment at runtime. \
         Use action 'set' with scope 'prx' or 'services' to route PRX traffic through the proxy"
    )]
    RuntimeMutationUnsupported { action: &'static str },
    /// `set` asked for (or would keep) the `environment` scope, which no
    /// longer applies anything: nothing is saved.
    #[error(
        "scope 'environment' is refused and nothing was changed: {}",
        ProxyConfig::ENVIRONMENT_SCOPE_INACTIVE
    )]
    EnvironmentScopeUnsupported,
}

pub struct ProxyConfigTool {
    config: SharedConfig,
    security: Arc<SecurityPolicy>,
}

impl ProxyConfigTool {
    pub const fn new(config: SharedConfig, security: Arc<SecurityPolicy>) -> Self {
        Self { config, security }
    }

    fn load_config_without_env(&self) -> anyhow::Result<Config> {
        let current = self.config.load_full();
        let contents = fs::read_to_string(&current.config_path).map_err(|error| {
            anyhow::anyhow!("Failed to read config file {}: {error}", current.config_path.display())
        })?;

        let mut parsed: Config = toml::from_str(&contents).map_err(|error| {
            anyhow::anyhow!("Failed to parse config file {}: {error}", current.config_path.display())
        })?;
        parsed.config_path = current.config_path.clone();
        parsed.workspace_dir = current.workspace_dir.clone();
        Ok(parsed)
    }

    fn require_write_access(&self) -> Option<ToolResult> {
        if !crate::tools::effective_autonomy::call_policy(&self.security).can_act() {
            return Some(ToolResult {
                success: false,
                output: String::new(),
                error: Some("Action blocked: autonomy is read-only".into()),
            });
        }

        None
    }

    fn authorize_resource_operation(
        &self,
        operation_name: &str,
        risk: ResourceRiskLevel,
        approval_grant: Option<&ApprovalGrant>,
    ) -> Option<ToolResult> {
        SideEffectGate::new(&crate::tools::effective_autonomy::call_policy(&self.security))
            .authorize_resource_operation(self.name(), operation_name, risk, approval_grant)
            .err()
            .map(|error| ToolResult {
                success: false,
                output: String::new(),
                error: Some(error),
            })
    }

    fn parse_scope(raw: &str) -> Option<ProxyScope> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "environment" | "env" => Some(ProxyScope::Environment),
            "prx" | "internal" | "core" => Some(ProxyScope::Prx),
            "services" | "service" => Some(ProxyScope::Services),
            _ => None,
        }
    }

    fn parse_string_list(raw: &Value, field: &str) -> anyhow::Result<Vec<String>> {
        if let Some(raw_string) = raw.as_str() {
            return Ok(raw_string
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(ToOwned::to_owned)
                .collect());
        }

        if let Some(array) = raw.as_array() {
            let mut out = Vec::new();
            for item in array {
                let value = item
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("'{field}' array must only contain strings"))?;
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
            }
            return Ok(out);
        }

        anyhow::bail!("'{field}' must be a string or string[]")
    }

    fn parse_optional_string_update(args: &Value, field: &str) -> anyhow::Result<MaybeSet<String>> {
        let Some(raw) = args.get(field) else {
            return Ok(MaybeSet::Unset);
        };

        if raw.is_null() {
            return Ok(MaybeSet::Null);
        }

        let value = raw
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("'{field}' must be a string or null"))?
            .trim()
            .to_string();

        let output = if value.is_empty() {
            MaybeSet::Null
        } else {
            MaybeSet::Set(value)
        };
        Ok(output)
    }

    /// A proxy URL as the model may see it: its `user:password@` replaced,
    /// the host kept (`secret_paths::ENDPOINT_PATHS` lists the proxy URLs).
    fn shown_url(url: Option<&str>) -> Option<String> {
        url.map(|url| crate::providers::redact_endpoint_userinfo(url).into_owned())
    }

    fn env_snapshot() -> Value {
        let var = |name: &str| Self::shown_url(std::env::var(name).ok().as_deref());
        json!({
            "HTTP_PROXY": var("HTTP_PROXY"),
            "HTTPS_PROXY": var("HTTPS_PROXY"),
            "ALL_PROXY": var("ALL_PROXY"),
            "NO_PROXY": std::env::var("NO_PROXY").ok(),
        })
    }

    fn proxy_json(proxy: &ProxyConfig) -> Value {
        json!({
            "configured": proxy.has_any_proxy_url(),
            "scope": proxy.scope,
            "http_proxy": Self::shown_url(proxy.http_proxy.as_deref()),
            "https_proxy": Self::shown_url(proxy.https_proxy.as_deref()),
            "all_proxy": Self::shown_url(proxy.all_proxy.as_deref()),
            "no_proxy": proxy.normalized_no_proxy(),
            "services": proxy.normalized_services(),
        })
    }

    fn handle_get(&self) -> anyhow::Result<ToolResult> {
        let file_proxy = self.load_config_without_env()?.proxy;
        let runtime_proxy = runtime_proxy_config();
        Ok(ToolResult {
            success: true,
            output: serde_json::to_string_pretty(&json!({
                "proxy": Self::proxy_json(&file_proxy),
                "runtime_proxy": Self::proxy_json(&runtime_proxy),
                "environment": Self::env_snapshot(),
            }))?,
            error: None,
        })
    }

    fn handle_list_services(&self) -> anyhow::Result<ToolResult> {
        Ok(ToolResult {
            success: true,
            output: serde_json::to_string_pretty(&json!({
                "supported_service_keys": ProxyConfig::supported_service_keys(),
                "supported_selectors": ProxyConfig::supported_service_selectors(),
                "usage_example": {
                    "action": "set",
                    "scope": "services",
                    "services": ["provider.openai", "tool.http_request", "channel.telegram"]
                }
            }))?,
            error: None,
        })
    }

    /// Reload the configuration files after a revision conflict, so the next
    /// attempt is based on the write that won. A process without a file
    /// watcher never sees that write otherwise.
    async fn reload_after_conflict(&self) -> anyhow::Result<()> {
        let manager = Arc::clone(&self.config);
        crate::runtime::blocking::spawn_blocking(move || manager.reload_from_disk(ConfigReloadTrigger::Tool))
            .await
            .map_err(|error| anyhow::anyhow!("configuration reload worker failed: {error}"))?
            .map(|_| ())
            .context("Failed to reload the configuration after a concurrent write")
    }

    /// The configuration `set` changes (the complete desired configuration,
    /// every `config.d` fragment and decrypted secret included) and the one
    /// it would store. Nothing is written: the change is classified first
    /// (D-049 C) and then saved as a configuration transaction (D-050).
    fn prepare_set(&self, args: &Value) -> anyhow::Result<PreparedSet> {
        // The snapshot and its revision are read together (D-051): the save
        // is bound to exactly the configuration the change was built on, so
        // a write that lands in between is a conflict, never silently undone.
        let desired = self.config.desired();
        let current = desired.config.as_ref().clone();
        let revision = ConfigTransactions::base_revision(&desired);
        let mut cfg = current.clone();
        let mut proxy = cfg.proxy.clone();

        if let Some(scope_raw) = args.get("scope") {
            let scope = scope_raw
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("'scope' must be a string"))?;
            proxy.scope = Self::parse_scope(scope)
                .ok_or_else(|| anyhow::anyhow!("Invalid scope '{scope}'. Use environment|prx|services"))?;
        }

        match Self::parse_optional_string_update(args, "http_proxy")? {
            MaybeSet::Set(update) => {
                proxy.http_proxy = Some(update);
            }
            MaybeSet::Null => {
                proxy.http_proxy = None;
            }
            MaybeSet::Unset => {}
        }

        match Self::parse_optional_string_update(args, "https_proxy")? {
            MaybeSet::Set(update) => {
                proxy.https_proxy = Some(update);
            }
            MaybeSet::Null => {
                proxy.https_proxy = None;
            }
            MaybeSet::Unset => {}
        }

        match Self::parse_optional_string_update(args, "all_proxy")? {
            MaybeSet::Set(update) => {
                proxy.all_proxy = Some(update);
            }
            MaybeSet::Null => {
                proxy.all_proxy = None;
            }
            MaybeSet::Unset => {}
        }

        // The environment scope applies nothing (PRX never writes the
        // process environment). Saving it would report an activation that
        // does not exist while traffic leaves directly, so the request is
        // refused, whether it names the scope or would keep a saved one.
        if proxy.scope == ProxyScope::Environment {
            return Err(ProxyEnvError::EnvironmentScopeUnsupported.into());
        }

        if let Some(no_proxy_raw) = args.get("no_proxy") {
            proxy.no_proxy = Self::parse_string_list(no_proxy_raw, "no_proxy")?;
        }

        if let Some(services_raw) = args.get("services") {
            proxy.services = Self::parse_string_list(services_raw, "services")?;
        }

        proxy.no_proxy = proxy.normalized_no_proxy();
        proxy.services = proxy.normalized_services();
        proxy.validate()?;

        cfg.proxy = proxy;
        Ok(PreparedSet {
            current,
            updated: cfg,
            revision,
        })
    }

    /// The approval tier of a `set`: the configuration plan's risk decides
    /// it, through the same classifier every configuration write uses
    /// (`config::manage::plan`). A proxy URL is an endpoint every
    /// credentialed request goes through, so re-pointing one (or adding
    /// userinfo) is high risk; a scope, service or `no_proxy` change is not.
    fn set_risk(current: &Config, updated: &Config) -> anyhow::Result<(ResourceRiskLevel, ConfigChangeSummary)> {
        let summary = ConfigChangeSummary::between(Some(current), updated)?;
        let risk = if summary.risk == ConfigChangeRisk::High {
            ResourceRiskLevel::High
        } else {
            ResourceRiskLevel::Medium
        };
        Ok((risk, summary))
    }

    async fn handle_set(&self, prepared: &PreparedSet, summary: &ConfigChangeSummary) -> anyhow::Result<ToolResult> {
        let cfg = &prepared.updated;
        let proxy = cfg.proxy.clone();
        // Saved through the transaction layer: history record, revision check
        // against the configuration the change was built on, compensating
        // restore if the runtime refuses it (D-050). The approval gate has
        // already approved the plan's risk; it confirms exactly the reasons
        // it classified, bound to that revision. A plan with more (the files
        // drifted from the desired configuration) is refused.
        let transactions = ConfigTransactions::new(Arc::clone(&self.config));
        let base_revision = prepared.revision.clone();
        let plan = transactions
            .plan(ConfigChange::Structured(Box::new(cfg.clone())))
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let confirmed = plan
            .summary()
            .risk_reasons
            .iter()
            .all(|reason| summary.risk_reasons.contains(reason));
        let outcome = transactions
            .apply(
                plan,
                ConfigActor::AgentProxyConfig,
                ApplyOptions {
                    expected_revision: base_revision.as_deref(),
                    confirm_high_risk: confirmed,
                    confirmed_revision: base_revision.as_deref(),
                },
            )
            .await
            .map_err(anyhow::Error::from)?;
        let report = &outcome.report;
        let active_proxy = self.config.load_full().proxy.clone();

        // The process environment is never written here (a `setenv` while
        // other threads read the environment is undefined behaviour). The
        // saved configuration reaches the in-process runtime proxy state
        // through the configuration generation; `environment` below is a
        // read-only snapshot of what the process was started with.

        Ok(ToolResult {
            success: true,
            output: serde_json::to_string_pretty(&json!({
                "message": if report.restart_required.iter().any(|field| field == "proxy") {
                    "Proxy configuration saved; process restart required before runtime activation"
                } else {
                    "Proxy configuration updated and activated"
                },
                "status": report.status(),
                "active_generation": report.active_generation.0,
                "restart_required": report.restart_required,
                "desired_proxy": Self::proxy_json(&proxy),
                "active_runtime_proxy": Self::proxy_json(&active_proxy),
                "environment": Self::env_snapshot(),
                // The plan's risk, which set the approval tier; reasons carry
                // paths only.
                "risk": summary.risk,
                "risk_reasons": summary.risk_reasons,
                "record_id": outcome.record_id,
            }))?,
            error: None,
        })
    }

    /// `apply_env` and `clear_env` used to write and remove the proxy
    /// variables of the running process. They are refused with a typed
    /// error: nothing mutates the process environment after startup.
    const fn refuse_env_mutation(action: &'static str) -> ProxyEnvError {
        ProxyEnvError::RuntimeMutationUnsupported { action }
    }
}

impl ProxyConfigTool {
    fn execution_schema(&self) -> &'static std::sync::Arc<serde_json::Value> {
        static SCHEMA: std::sync::LazyLock<std::sync::Arc<serde_json::Value>> = std::sync::LazyLock::new(|| {
            std::sync::Arc::new({
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["get", "set", "list_services", "apply_env", "clear_env"],
                            "default": "get",
                            "description": "Action to perform: 'get' reads the effective proxy settings, 'set' writes them, 'list_services' lists the routable service selectors. 'apply_env' and 'clear_env' are always refused: PRX never modifies the process environment. Defaults to 'get'."
                        },
                        "scope": {
                            "type": "string",
                            "enum": ["environment", "env", "prx", "internal", "core", "services", "service"],
                            "description": "Proxy scope. Canonical values: prx, services. 'environment' (alias 'env') is refused by 'set': it is inactive because PRX never modifies the process environment."
                        },
                        "http_proxy": {
                            "type": ["string", "null"],
                            "description": "HTTP proxy URL. Empty string or null clears it"
                        },
                        "https_proxy": {
                            "type": ["string", "null"],
                            "description": "HTTPS proxy URL. Empty string or null clears it"
                        },
                        "all_proxy": {
                            "type": ["string", "null"],
                            "description": "Fallback proxy URL for all protocols. Empty string or null clears it"
                        },
                        "no_proxy": {
                            "description": "Comma-separated string or array of NO_PROXY entries",
                            "oneOf": [
                                {"type": "string"},
                                {"type": "array", "items": {"type": "string"}}
                            ]
                        },
                        "services": {
                            "description": "Comma-separated string or array of service selectors; required when 'set' targets scope=services",
                            "oneOf": [
                                {"type": "string", "minLength": 1},
                                {"type": "array", "items": {"type": "string"}, "minItems": 1}
                            ]
                        }
                    },
                    "allOf": [{
                        "if": {
                            "properties": {
                                "action": {"const": "set"},
                                "scope": {"enum": ["services", "service"]}
                            },
                            "required": ["action", "scope"]
                        },
                        "then": {"required": ["services"]}
                    }]
                })
            })
        });
        &SCHEMA
    }
}

#[async_trait]
impl Tool for ProxyConfigTool {
    fn name(&self) -> &str {
        "proxy_config"
    }

    fn description(&self) -> &str {
        "Manage PRX proxy settings (scope: prx | services): 'get' reads the effective settings, 'set' writes them, 'list_services' lists the routable service selectors; 'apply_env', 'clear_env' and scope 'environment' are refused (PRX never modifies the process environment)"
    }

    fn parameters_schema(&self) -> serde_json::Value {
        crate::tools::schema::publish_flat_schema(self.execution_schema())
    }

    fn execution_parameters_schema(&self) -> Option<std::sync::Arc<serde_json::Value>> {
        Some(std::sync::Arc::clone(self.execution_schema()))
    }

    async fn execute(&self, mut args: Value) -> anyhow::Result<ToolResult> {
        crate::tools::schema::validate_execution_contract(self.name(), self.execution_schema(), &mut args)?;
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("get")
            .to_ascii_lowercase();
        let approval_grant = ApprovalGrant::from_runtime_args(self.name(), &args);

        let result = match action.as_str() {
            "get" => {
                if let Some(blocked) = self.authorize_resource_operation(
                    "proxy_config:show",
                    ResourceRiskLevel::Low,
                    approval_grant.as_ref(),
                ) {
                    return Ok(blocked);
                }
                self.handle_get()
            }
            "list_services" => self.handle_list_services(),
            "set" => {
                if let Some(blocked) = self.require_write_access() {
                    return Ok(blocked);
                }
                // Classify before approval: the plan's risk is the approval
                // tier (D-049 C). At `supervised` a high-risk set needs a
                // runtime grant; at `full` it is approved (D-037).
                //
                // A write that lost a race with another configuration writer
                // (a revision conflict) is built again on the configuration
                // that writer left: the files are reloaded, this call's own
                // change is re-applied to the fresh snapshot and saved, until
                // it lands. Every conflict is another writer's commit, so with
                // k concurrent writers one call retries at most k-1 times.
                loop {
                    let attempt = match self.prepare_set(&args).and_then(|prepared| {
                        Self::set_risk(&prepared.current, &prepared.updated).map(|risk| (prepared, risk))
                    }) {
                        Ok((prepared, (risk, summary))) => {
                            if let Some(blocked) =
                                self.authorize_resource_operation("proxy_config:set", risk, approval_grant.as_ref())
                            {
                                return Ok(blocked);
                            }
                            self.handle_set(&prepared, &summary).await
                        }
                        Err(error) => Err(error),
                    };
                    let conflict = attempt.as_ref().err().is_some_and(|error| {
                        matches!(
                            error.downcast_ref::<ConfigTransactionError>(),
                            Some(ConfigTransactionError::Conflict(_))
                        )
                    });
                    if !conflict {
                        break attempt;
                    }
                    tracing::debug!("proxy_config set met a concurrent configuration write; applying it again");
                    if let Err(error) = self.reload_after_conflict().await {
                        break Err(error);
                    }
                }
            }
            "apply_env" | "clear_env" => {
                if let Some(blocked) = self.require_write_access() {
                    return Ok(blocked);
                }

                let operation_name = match action.as_str() {
                    "apply_env" => "proxy_config:set",
                    "clear_env" => "proxy_config:unset",
                    other => anyhow::bail!("Unknown proxy sub-action '{other}'"),
                };
                if let Some(blocked) = self.authorize_resource_operation(
                    operation_name,
                    ResourceRiskLevel::Medium,
                    approval_grant.as_ref(),
                ) {
                    return Ok(blocked);
                }

                match action.as_str() {
                    "apply_env" => Err(Self::refuse_env_mutation("apply_env").into()),
                    "clear_env" => Err(Self::refuse_env_mutation("clear_env").into()),
                    other => anyhow::bail!("Unknown proxy sub-action '{other}'"),
                }
            }
            _ => anyhow::bail!("Unknown action '{action}'. Valid: get, set, list_services, apply_env, clear_env"),
        };

        match result {
            Ok(outcome) => Ok(outcome),
            Err(error) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(error.to_string()),
            }),
        }
    }
    fn tier(&self) -> ToolTier {
        ToolTier::Extended
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::System]
    }
}

#[allow(clippy::indexing_slicing)]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::{AutonomyLevel, SecurityPolicy};
    use tempfile::TempDir;

    fn test_security() -> Arc<SecurityPolicy> {
        Arc::new(SecurityPolicy {
            autonomy: AutonomyLevel::Full,
            workspace_dir: std::env::temp_dir(),
            ..SecurityPolicy::default()
        })
    }

    fn supervised_security() -> Arc<SecurityPolicy> {
        Arc::new(SecurityPolicy {
            autonomy: AutonomyLevel::Supervised,
            workspace_dir: std::env::temp_dir(),
            ..SecurityPolicy::default()
        })
    }

    async fn test_config(tmp: &TempDir) -> SharedConfig {
        let config = Config {
            workspace_dir: tmp.path().join("workspace"),
            config_path: tmp.path().join("config.toml"),
            ..Config::default()
        };
        config.save().await.unwrap();
        crate::config::new_shared(config)
    }

    /// The shared action contract every action-dispatched tool is held to:
    /// the tool-list description and the `action` parameter's own description
    /// must each name every enumerated action, and no parameter may ship
    /// undescribed.
    #[tokio::test]
    async fn proxy_config_action_tool_contract() {
        let tool = ProxyConfigTool::new(crate::config::new_shared(Config::default()), test_security());
        crate::tools::schema::assert_flat_execution_contract(&tool, tool.execution_schema()).await;
        crate::tools::schema::action_contract::assert_action_tool_contract(
            tool.name(),
            tool.description(),
            tool.execution_schema(),
        );
    }

    #[tokio::test]
    async fn list_services_action_returns_known_keys() {
        let tmp = TempDir::new().unwrap();
        let tool = ProxyConfigTool::new(test_config(&tmp).await, test_security());

        let result = tool.execute(json!({"action": "list_services"})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("provider.openai"));
        assert!(result.output.contains("tool.http_request"));
    }

    #[tokio::test]
    async fn set_scope_services_requires_services_entries() {
        let tmp = TempDir::new().unwrap();
        let tool = ProxyConfigTool::new(test_config(&tmp).await, test_security());

        let before = fs::read(&tool.config.load().config_path).unwrap();
        let result = tool
            .execute(json!({
                "action": "set",
                "enabled": true,
                "scope": "services",
                "http_proxy": "http://127.0.0.1:7890",
                "services": []
            }))
            .await
            .unwrap_err();
        let typed = result
            .downcast_ref::<crate::tools::schema::ToolArgumentError>()
            .unwrap();
        assert!(typed.issues.iter().any(|issue| issue.path == "$.services"));
        assert!(typed.issues.iter().any(|issue| issue.path == "$.enabled"));
        assert_eq!(fs::read(&tool.config.load().config_path).unwrap(), before);
        let valid = tool
            .execute(json!({
                "action": "set", "scope": "services",
                "http_proxy": "http://127.0.0.1:7890", "services": ["provider.openai"]
            }))
            .await
            .unwrap();
        assert!(valid.success, "{:?}", valid.error);
    }

    #[tokio::test]
    async fn schema_requires_nonempty_services_for_service_scope_aliases() {
        let tmp = TempDir::new().unwrap();
        let tool = ProxyConfigTool::new(test_config(&tmp).await, test_security());
        let schema = tool.execution_schema();

        for scope in ["services", "service"] {
            assert!(
                !crate::tools::schema::validate_tool_arguments(schema, &json!({"action": "set", "scope": scope}))
                    .is_empty(),
                "expected a non-empty value"
            );
            assert!(
                crate::tools::schema::validate_tool_arguments(
                    schema,
                    &json!({"action": "set", "scope": scope, "services": ["provider.openai"]})
                )
                .is_empty(),
                "expected an empty value"
            );
        }
    }

    #[tokio::test]
    async fn set_requires_runtime_grant_in_supervised_mode() {
        let tmp = TempDir::new().unwrap();
        let tool = ProxyConfigTool::new(test_config(&tmp).await, supervised_security());

        let result = tool
            .execute(json!({
                "action": "set",
                "http_proxy": "http://127.0.0.1:7890"
            }))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(result.error.unwrap_or_default().contains("runtime approval grant"));
    }

    #[tokio::test]
    async fn set_accepts_matching_resource_grant_in_supervised_mode() {
        let tmp = TempDir::new().unwrap();
        let tool = ProxyConfigTool::new(test_config(&tmp).await, supervised_security());
        let grant = ApprovalGrant::for_resource_operation("proxy_config", "proxy_config:set", "test", None);

        let result = tool
            .execute(json!({
                "action": "set",
                "http_proxy": "http://127.0.0.1:7890",
                (crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG): serde_json::to_value(grant).unwrap()
            }))
            .await
            .unwrap();

        assert!(result.success, "{:?}", result.error);
    }

    #[tokio::test]
    async fn set_and_get_round_trip_proxy_scope() {
        let tmp = TempDir::new().unwrap();
        let tool = ProxyConfigTool::new(test_config(&tmp).await, test_security());

        let set_result = tool
            .execute(json!({
                "action": "set",
                "scope": "services",
                "http_proxy": "http://127.0.0.1:7890",
                "services": ["provider.openai", "tool.http_request"]
            }))
            .await
            .unwrap();
        assert!(set_result.success, "{:?}", set_result.error);
        let set_output: Value = serde_json::from_str(&set_result.output).unwrap();
        assert_eq!(set_output["status"], "restart_required");
        assert_eq!(set_output["restart_required"], json!(["proxy"]));
        assert!(
            set_output["message"]
                .as_str()
                .unwrap_or_default()
                .contains("restart required")
        );
        assert_eq!(set_output["active_runtime_proxy"]["configured"], false);
        assert_eq!(set_output["desired_proxy"]["configured"], true);

        let get_result = tool.execute(json!({"action": "get"})).await.unwrap();
        assert!(get_result.success);
        assert!(get_result.output.contains("provider.openai"));
        assert!(get_result.output.contains("services"));
    }

    #[tokio::test]
    async fn set_null_and_empty_string_proxy_url_each_clear_the_existing_value() {
        // A null URL clears the value as an empty string does (bb95895d5).
        let tmp = TempDir::new().unwrap();
        let tool = ProxyConfigTool::new(test_config(&tmp).await, test_security());

        for clear in [json!(null), json!("")] {
            let set_result = tool
                .execute(json!({
                    "action": "set",
                    "http_proxy": "http://127.0.0.1:7890"
                }))
                .await
                .unwrap();
            assert!(set_result.success, "{:?}", set_result.error);
            assert_eq!(
                tool.config.desired().config.proxy.http_proxy.as_deref(),
                Some("http://127.0.0.1:7890"),
                "the proxy must be set before it is cleared"
            );

            let clear_result = tool
                .execute(json!({"action": "set", "http_proxy": clear}))
                .await
                .unwrap();
            assert!(clear_result.success, "{clear}: {:?}", clear_result.error);
            assert_eq!(
                tool.config.desired().config.proxy.http_proxy,
                None,
                "{clear} must clear the stored proxy URL"
            );

            let get_result = tool.execute(json!({"action": "get"})).await.unwrap();
            assert!(get_result.success);
            let parsed: Value = serde_json::from_str(&get_result.output).unwrap();
            assert!(parsed["proxy"]["http_proxy"].is_null(), "{clear}: {parsed}");
            assert!(parsed["runtime_proxy"]["http_proxy"].is_null(), "{clear}: {parsed}");
        }
    }

    const PROXY_ENV_NAMES: [&str; 8] = [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ];

    fn proxy_env() -> Vec<Option<std::ffi::OsString>> {
        PROXY_ENV_NAMES.iter().map(std::env::var_os).collect()
    }

    /// Deadline of every await in these tests (AGENTS §3.9).
    const TEST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

    async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(TEST_DEADLINE, future)
            .await
            .expect("test: the step must finish within the deadline")
    }

    /// M4, RED before: `apply_env` and `clear_env` called `set_var` /
    /// `remove_var` inside the multi-threaded runtime. After: both are
    /// refused with a typed error and the process environment is untouched.
    #[tokio::test]
    async fn env_actions_are_refused_and_never_touch_the_process_environment() {
        let tmp = TempDir::new().expect("test: temp dir");
        let tool = ProxyConfigTool::new(within(test_config(&tmp)).await, test_security());
        let before = proxy_env();

        for action in ["apply_env", "clear_env"] {
            let result = within(tool.execute(json!({"action": action})))
                .await
                .expect("test: a refused action is a tool result, not a crash");
            assert!(!result.success, "{action} must be refused");
            let error = result.error.unwrap_or_default();
            assert!(
                error.contains(action) && error.contains("does not modify the process environment"),
                "{action}: the refusal must name the action and the reason, got {error}"
            );
        }
        assert_eq!(
            ProxyConfigTool::refuse_env_mutation("apply_env"),
            ProxyEnvError::RuntimeMutationUnsupported { action: "apply_env" },
            "the refusal is the typed error"
        );
        assert_eq!(proxy_env(), before, "the process environment must be unchanged");
    }

    /// Review r1 finding 2, RED before: a `set` with scope `environment`
    /// answered "updated and activated" although nothing applies that scope.
    /// After: it is refused with the typed error and the migration text, and
    /// neither the configuration file nor the environment changes.
    #[tokio::test]
    async fn set_with_environment_scope_is_refused_and_changes_nothing() {
        const PROXY_URL: &str = "http://proxy-m4-sentinel.example:3128";
        let tmp = TempDir::new().expect("test: temp dir");
        let tool = ProxyConfigTool::new(within(test_config(&tmp)).await, test_security());
        let config_path = tool.config.load().config_path.clone();
        let file_before = fs::read(&config_path).expect("test: config file is readable");
        let env_before = proxy_env();

        for scope in ["environment", "env"] {
            let result = within(tool.execute(json!({"action": "set", "scope": scope, "http_proxy": PROXY_URL})))
                .await
                .expect("test: a refused set is a tool result, not a crash");
            assert!(!result.success, "scope '{scope}' must be refused");
            let error = result.error.unwrap_or_default();
            assert_eq!(
                error,
                ProxyEnvError::EnvironmentScopeUnsupported.to_string(),
                "scope '{scope}': the refusal is the typed error"
            );
            assert!(
                error.contains("nothing was changed") && error.contains("prx") && error.contains("services"),
                "the refusal must carry the migration text, got {error}"
            );
        }

        assert_eq!(
            fs::read(&config_path).expect("test: config file is readable"),
            file_before,
            "a refused set must not write the configuration"
        );
        let desired = tool.config.desired().config.proxy.clone();
        assert_ne!(desired.scope, ProxyScope::Environment, "the refused scope is not saved");
        assert!(desired.http_proxy.is_none(), "the refused URL is not saved");
        assert_eq!(proxy_env(), env_before, "the process environment must be unchanged");
    }

    /// RED before SECRETS-OTHER: `set` and `get` returned a proxy URL's
    /// `user:password@` to the model verbatim. After: the URLs are shown with
    /// only their userinfo replaced; the stored value keeps the credential.
    #[tokio::test]
    async fn proxy_urls_are_shown_without_their_userinfo() {
        const PASSWORD: &str = "userinfo-sentinel-proxy-pw";
        let tmp = TempDir::new().unwrap();
        let shared = test_config(&tmp).await;
        let tool = ProxyConfigTool::new(Arc::clone(&shared), test_security());

        let set_result = tool
            .execute(json!({
                "action": "set",
                "http_proxy": format!("http://proxy-user:{PASSWORD}@127.0.0.1:7890"),
                "all_proxy": format!("socks5://proxy-user:{PASSWORD}@127.0.0.1:7891"),
            }))
            .await
            .unwrap();
        assert!(set_result.success, "{:?}", set_result.error);
        assert!(
            !set_result.output.contains(PASSWORD),
            "set leaked: {}",
            set_result.output
        );
        assert!(
            set_result.output.contains("http://[redacted]@127.0.0.1:7890"),
            "{}",
            set_result.output
        );

        let get_result = tool.execute(json!({"action": "get"})).await.unwrap();
        assert!(get_result.success);
        assert!(
            !get_result.output.contains(PASSWORD),
            "get leaked: {}",
            get_result.output
        );
        assert!(
            get_result.output.contains("socks5://[redacted]@127.0.0.1:7891"),
            "{}",
            get_result.output
        );

        assert_eq!(
            shared.desired().config.proxy.http_proxy.as_deref(),
            Some(format!("http://proxy-user:{PASSWORD}@127.0.0.1:7890").as_str()),
            "the stored proxy keeps its credential"
        );
    }

    /// D-049 C, RED before SECRETS-h (R-SECRETSfg P17): `set` re-pointed
    /// every credentialed request through a proxy at a fixed Medium tier,
    /// outside the configuration plan. After: the plan classifies the change;
    /// a new proxy URL is high risk (an endpoint every credentialed request
    /// goes through, here with userinfo), the approval tier is High, and the
    /// output reports the risk and its reasons by path only. At `full`
    /// autonomy it is approved (D-037); a scope-only change stays below High.
    #[tokio::test]
    async fn set_is_classified_by_the_configuration_plan() {
        const PASSWORD: &str = "userinfo-sentinel-proxy-plan";
        let tmp = TempDir::new().unwrap();
        let tool = ProxyConfigTool::new(test_config(&tmp).await, test_security());

        let result = tool
            .execute(json!({
                "action": "set",
                "https_proxy": format!("http://proxy-user:{PASSWORD}@127.0.0.1:7890"),
            }))
            .await
            .unwrap();
        assert!(result.success, "{:?}", result.error);
        assert!(!result.output.contains(PASSWORD), "{}", result.output);
        let output: Value = serde_json::from_str(&result.output).unwrap();
        assert_eq!(output["risk"], json!("high"), "{}", result.output);
        let reasons = output["risk_reasons"].to_string();
        assert!(reasons.contains("endpoint_changed"), "{reasons}");
        assert!(reasons.contains("proxy.https_proxy"), "{reasons}");

        let result = tool
            .execute(json!({"action": "set", "no_proxy": ["localhost"]}))
            .await
            .unwrap();
        assert!(result.success, "{:?}", result.error);
        let output: Value = serde_json::from_str(&result.output).unwrap();
        assert_eq!(output["risk"], json!("low"), "{}", result.output);
    }

    /// D-049 C: at `supervised` a high-risk `set` without a runtime grant is
    /// refused before anything is written.
    #[tokio::test]
    async fn a_high_risk_set_needs_approval_when_supervised() {
        let tmp = TempDir::new().unwrap();
        let tool = ProxyConfigTool::new(test_config(&tmp).await, supervised_security());
        let before = std::fs::read_to_string(tmp.path().join("config.toml")).unwrap();
        let result = tool
            .execute(json!({"action": "set", "http_proxy": "http://127.0.0.1:7890"}))
            .await
            .unwrap();
        assert!(!result.success, "{}", result.output);
        assert_eq!(std::fs::read_to_string(tmp.path().join("config.toml")).unwrap(), before);
    }

    /// D-050 item 6, RED before SECRETS-i (R-SECRETSfg H-8): `set` saved
    /// straight to `config.toml`, outside the transaction layer (no history
    /// record, no revision check). After: it is a configuration transaction:
    /// the output names the history record, and a file changed since the
    /// configuration was read is reloaded before the change is applied on top
    /// of it (FU-CONFIG-RETRY-LIVENESS).
    #[tokio::test]
    async fn set_is_a_configuration_transaction() {
        let tmp = TempDir::new().unwrap();
        let tool = ProxyConfigTool::new(test_config(&tmp).await, test_security());

        let result = tool
            .execute(json!({"action": "set", "no_proxy": ["localhost"]}))
            .await
            .unwrap();
        assert!(result.success, "{:?}", result.error);
        let output: Value = serde_json::from_str(&result.output).unwrap();
        assert!(output["record_id"].is_string(), "{}", result.output);

        // Another writer changes the file; the tool has not seen it.
        let path = tmp.path().join("config.toml");
        let edited = format!("{}\n# edited by hand\n", std::fs::read_to_string(&path).unwrap());
        std::fs::write(&path, &edited).unwrap();
        let result = tool
            .execute(json!({"action": "set", "no_proxy": ["localhost", "example.invalid"]}))
            .await
            .unwrap();
        assert!(result.success, "a stale set reloads and lands: {:?}", result.error);
    }

    /// D-051, RED before SECRETS-j (R-SECRETSfg I-1): `set` built its change
    /// from one snapshot but read the revision it saved against later, at
    /// save time. A low-risk write landing in between was then silently
    /// reverted (the candidate was the old snapshot plus the proxy change).
    /// After: the revision is captured with the snapshot, the stale save is
    /// a conflict, and the interleaved change survives.
    #[tokio::test]
    async fn an_interleaved_write_is_never_reverted() {
        let tmp = TempDir::new().unwrap();
        let shared = test_config(&tmp).await;
        let tool = ProxyConfigTool::new(Arc::clone(&shared), test_security());

        let prepared = tool.prepare_set(&json!({"no_proxy": ["localhost"]})).unwrap();
        let (_, summary) = ProxyConfigTool::set_risk(&prepared.current, &prepared.updated).unwrap();

        // Another writer commits a low-risk change after the snapshot.
        let desired = shared.desired();
        let mut other = desired.config.as_ref().clone();
        other.default_temperature = 0.33;
        let transactions = ConfigTransactions::new(Arc::clone(&shared));
        let base = ConfigTransactions::base_revision(&desired);
        let plan = transactions
            .plan(ConfigChange::Structured(Box::new(other)))
            .await
            .unwrap();
        transactions
            .apply(
                plan,
                ConfigActor::GatewayConfigApi,
                ApplyOptions {
                    expected_revision: base.as_deref(),
                    ..ApplyOptions::default()
                },
            )
            .await
            .unwrap();
        assert!((shared.desired().config.default_temperature - 0.33).abs() < 1e-9);

        let result = tool.handle_set(&prepared, &summary).await;
        assert!(
            result.is_err(),
            "a save built on the old snapshot must conflict: {result:?}"
        );
        assert!(
            (shared.desired().config.default_temperature - 0.33).abs() < 1e-9,
            "the interleaved change must survive"
        );
        let on_disk = std::fs::read_to_string(tmp.path().join("config.toml")).unwrap();
        assert!(on_disk.contains("default_temperature = 0.33"), "{on_disk}");
    }
}
