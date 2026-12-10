//! Managed OAuth integration tool backed by the Composio v3/v2 platform API.

mod operations;
#[cfg(test)]
mod tests;
mod transport;

pub use self::operations::{ComposioAction, ComposioConnectionLink};

use self::operations::canonical_entity_id;
use self::transport::ComposioHttpTransport;
use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::security::policy::{ApprovalGrant, ResourceRiskLevel, SideEffectGate, ToolOperation};
use crate::security::{SecurityPolicy, op_id};
use async_trait::async_trait;
use parking_lot::RwLock;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

/// Maximum number of items rendered inline before summarizing the remainder.
const DISPLAY_PAGE_CAP: usize = 20;

/// Managed SaaS integration proxy tool (`"composio"`).
pub struct ComposioTool {
    transport: ComposioHttpTransport,
    default_entity: String,
    security_policy: Arc<SecurityPolicy>,
    account_cache: RwLock<HashMap<String, String>>,
}

impl std::fmt::Debug for ComposioTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ComposioTool")
            .field("api_key", &"[REDACTED]")
            .field("transport", &self.transport)
            .field("default_entity", &self.default_entity)
            .finish_non_exhaustive()
    }
}

impl ComposioTool {
    /// Construct a `ComposioTool` bound to an encrypted secret-store API key, optional
    /// default entity identifier, and the active runtime [`SecurityPolicy`].
    pub fn new(api_key: &str, default_entity_id: Option<&str>, security: Arc<SecurityPolicy>) -> Self {
        Self {
            transport: ComposioHttpTransport::new(api_key),
            default_entity: canonical_entity_id(default_entity_id),
            security_policy: security,
            account_cache: RwLock::new(HashMap::new()),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_transport(mut self, client: reqwest::Client, origin: impl Into<String>) -> Self {
        self.transport = self.transport.with_override(client, origin.into());
        self
    }

    fn execution_contract() -> &'static Arc<Value> {
        static CONTRACT: LazyLock<Arc<Value>> = LazyLock::new(|| {
            let root = json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "description": "The operation: 'list' (list available actions), 'list_accounts'/'connected_accounts' (list connected accounts), 'execute' (run an action), or 'connect' (get OAuth URL)",
                        "enum": ["list", "list_accounts", "connected_accounts", "execute", "connect"]
                    },
                    "app": {
                        "type": "string",
                        "description": "Toolkit slug filter for 'list' or 'list_accounts', optional app hint for 'execute', or toolkit/app for 'connect' (e.g. 'gmail', 'notion', 'github')"
                    },
                    "action_name": {
                        "type": "string",
                        "description": "Action/tool identifier for 'execute' (legacy aliases supported)"
                    },
                    "tool_slug": {
                        "type": "string",
                        "description": "Preferred v3 tool slug for 'execute' (alias of action_name)"
                    },
                    "params": {
                        "type": "object",
                        "description": "Parameters to pass to the action"
                    },
                    "entity_id": {
                        "type": "string",
                        "description": "Entity/user ID for multi-user setups (defaults to composio.entity_id from config)"
                    },
                    "auth_config_id": {
                        "type": "string",
                        "description": "Optional Composio v3 auth config id for the 'connect' flow"
                    },
                    "connected_account_id": {
                        "type": "string",
                        "description": "Optional connected account ID for execute flow when a specific account is required"
                    }
                }
            });
            let with_connect = crate::tools::schema::with_action_alternatives(
                root,
                "action",
                "connect",
                &[&["app"], &["auth_config_id"]],
            );
            let with_execute = crate::tools::schema::with_action_alternatives(
                with_connect,
                "action",
                "execute",
                &[&["tool_slug"], &["action_name"]],
            );
            Arc::new(with_execute)
        });
        &CONTRACT
    }

    fn authorize_side_effect(&self, gate_scope: &str, canonical_op: &str, args: &Value) -> Result<(), String> {
        let effective = crate::tools::effective_autonomy::call_policy(&self.security_policy);
        effective.enforce_tool_operation(ToolOperation::Act, gate_scope)?;

        let grant = ApprovalGrant::from_runtime_args(self.name(), args);
        SideEffectGate::new(&effective)
            .authorize_resource_operation(self.name(), canonical_op, ResourceRiskLevel::High, grant.as_ref())
            .map(|_| ())
    }

    async fn handle_list_tools(&self, app_filter: Option<&str>) -> ToolResult {
        match self.list_actions(app_filter).await {
            Ok(catalogue) => {
                let count = catalogue.len();
                let lines: Vec<String> = catalogue
                    .iter()
                    .take(DISPLAY_PAGE_CAP)
                    .map(|item| {
                        let toolkit = item.app_name.as_deref().unwrap_or("?");
                        let summary = item.description.as_deref().unwrap_or("");
                        format!("- {} ({toolkit}): {summary}", item.name)
                    })
                    .collect();
                let overflow = if count > DISPLAY_PAGE_CAP {
                    format!("\n... and {} more", count - DISPLAY_PAGE_CAP)
                } else {
                    String::new()
                };
                ToolResult {
                    success: true,
                    output: format!("Found {count} available actions:\n{}{overflow}", lines.join("\n")),
                    error: None,
                }
            }
            Err(err) => ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("Failed to list actions: {err}")),
            },
        }
    }

    async fn handle_list_accounts(&self, app_filter: Option<&str>, entity_id: &str) -> ToolResult {
        match self.fetch_connected_accounts(app_filter, Some(entity_id)).await {
            Ok(records) if records.is_empty() => {
                let qualifier = app_filter.map(|app| format!(" for app '{app}'")).unwrap_or_default();
                ToolResult {
                    success: true,
                    output: format!(
                        "No connected accounts found{qualifier} for entity '{entity_id}'. Run action='connect' first."
                    ),
                    error: None,
                }
            }
            Ok(records) => {
                let count = records.len();
                let lines: Vec<String> = records
                    .iter()
                    .take(DISPLAY_PAGE_CAP)
                    .map(|acct| {
                        let toolkit = acct.toolkit_label().unwrap_or("?");
                        format!("- {} [{}] toolkit={toolkit}", acct.id, acct.status)
                    })
                    .collect();
                let overflow = if count > DISPLAY_PAGE_CAP {
                    format!("\n... and {} more", count - DISPLAY_PAGE_CAP)
                } else {
                    String::new()
                };
                ToolResult {
                    success: true,
                    output: format!(
                        "Found {count} connected accounts (entity '{entity_id}'):\n{}{overflow}\nPass connected_account_id in action='execute' when targeting a specific account.",
                        lines.join("\n")
                    ),
                    error: None,
                }
            }
            Err(err) => ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("Failed to list connected accounts: {err}")),
            },
        }
    }

    async fn handle_execute(&self, args: &Value, entity_id: &str) -> anyhow::Result<ToolResult> {
        let target_action = args
            .get("tool_slug")
            .or_else(|| args.get("action_name"))
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("execute requires 'tool_slug' or 'action_name'"))?;

        let operation_id = op_id::op_id(self.name(), "execute", &[target_action]);
        if let Err(denial) = self.authorize_side_effect("composio.execute", &operation_id, args) {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(denial),
            });
        }

        let app_hint = args.get("app").and_then(Value::as_str);
        let arguments = args.get("params").cloned().unwrap_or_else(|| json!({}));
        let account_ref = args.get("connected_account_id").and_then(Value::as_str);

        match self
            .execute_action(target_action, app_hint, arguments, Some(entity_id), account_ref)
            .await
        {
            Ok(payload) => {
                let formatted = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
                Ok(ToolResult {
                    success: true,
                    output: formatted,
                    error: None,
                })
            }
            Err(err) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("Action execution failed: {err}")),
            }),
        }
    }

    async fn handle_connect(&self, args: &Value, entity_id: &str) -> anyhow::Result<ToolResult> {
        let app_name = args.get("app").and_then(Value::as_str);
        let auth_cfg = args.get("auth_config_id").and_then(Value::as_str);
        if app_name.is_none() && auth_cfg.is_none() {
            anyhow::bail!("connect requires either 'app' or 'auth_config_id'");
        }

        let connect_subject = app_name.or(auth_cfg).unwrap_or("");
        let operation_id = op_id::op_id(self.name(), "connect", &[connect_subject]);
        if let Err(denial) = self.authorize_side_effect("composio.connect", &operation_id, args) {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(denial),
            });
        }

        match self.get_connection_url(app_name, auth_cfg, entity_id).await {
            Ok(link) => {
                let display_target = app_name.or(auth_cfg).unwrap_or("configured integration");
                let mut text = format!("Open this URL to connect {display_target}:\n{}", link.redirect_url);
                if let Some(acct_id) = link.connected_account_id.as_deref() {
                    if let Some(toolkit) = app_name {
                        self.remember_connected_account(toolkit, entity_id, acct_id);
                    }
                    text.push_str(&format!("\nConnected account ID: {acct_id}"));
                }
                Ok(ToolResult {
                    success: true,
                    output: text,
                    error: None,
                })
            }
            Err(err) => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("Failed to get connection URL: {err}")),
            }),
        }
    }
}

#[async_trait]
impl Tool for ComposioTool {
    fn name(&self) -> &str {
        "composio"
    }

    fn description(&self) -> &str {
        "Integrate with 1000+ OAuth SaaS toolkits through Composio (GitHub, Gmail, Notion, Slack, Linear, and more). \
         Pass action='list' to browse available tools, \
         action='list_accounts' or action='connected_accounts' to inspect active OAuth connections, \
         action='execute' with tool_slug or action_name and params to invoke an integration, \
         or action='connect' with app or auth_config_id to generate an OAuth authorization URL."
    }

    fn parameters_schema(&self) -> Value {
        crate::tools::schema::publish_flat_schema(Self::execution_contract())
    }

    fn execution_parameters_schema(&self) -> Option<Arc<Value>> {
        Some(Arc::clone(Self::execution_contract()))
    }

    async fn execute(&self, mut args: Value) -> anyhow::Result<ToolResult> {
        crate::tools::schema::validate_execution_contract(self.name(), Self::execution_contract(), &mut args)?;

        let verb = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("missing required 'action' string parameter"))?;
        let entity_id = args
            .get("entity_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(self.default_entity.as_str());

        match verb {
            "list" | "list_tools" | "list_actions" => {
                let app_filter = args.get("app").and_then(Value::as_str);
                Ok(self.handle_list_tools(app_filter).await)
            }
            "list_accounts" | "connected_accounts" => {
                let app_filter = args.get("app").and_then(Value::as_str);
                Ok(self.handle_list_accounts(app_filter, entity_id).await)
            }
            "execute" => self.handle_execute(&args, entity_id).await,
            "connect" => self.handle_connect(&args, entity_id).await,
            other => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!(
                    "Unsupported composio action '{other}'; expected 'list', 'list_accounts', 'connected_accounts', 'execute', or 'connect'."
                )),
            }),
        }
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Extended
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Automation]
    }
}
