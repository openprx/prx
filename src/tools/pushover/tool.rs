//! `PushoverTool` trait implementation and runtime `SideEffectGate` authorization.

use super::credentials::{NotificationPayload, parameters_contract, read_workspace_credentials, send_pushover_message};
use crate::security::policy::{ApprovalGrant, ResourceRiskLevel, SideEffectGate};
use crate::security::{SecurityPolicy, op_id};
use crate::tools::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use async_trait::async_trait;
use serde_json::Value;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::sync::Arc;

const TOOL_NAME: &str = "pushover";
const TOOL_DESCRIPTION: &str =
    "Send a Pushover notification to your device. Requires PUSHOVER_TOKEN and PUSHOVER_USER_KEY in .env file.";
const TOOL_CATEGORIES: &[ToolCategory] = &[ToolCategory::Communication];
const PRIORITY_BOUNDS: RangeInclusive<i64> = -2..=2;

/// Push notification tool delivering device alerts through Pushover.
pub struct PushoverTool {
    policy: Arc<SecurityPolicy>,
    workspace_root: PathBuf,
}

impl PushoverTool {
    /// Construct a `PushoverTool` reading `.env` credentials from `workspace_dir`.
    #[must_use]
    pub const fn new(security: Arc<SecurityPolicy>, workspace_dir: PathBuf) -> Self {
        Self {
            policy: security,
            workspace_root: workspace_dir,
        }
    }

    #[cfg(test)]
    pub(super) async fn load_credentials_for_test(&self) -> anyhow::Result<(String, String)> {
        read_workspace_credentials(&self.workspace_root).await
    }
}

fn denied_result(message: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(message.into()),
    }
}

#[async_trait]
impl Tool for PushoverTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        TOOL_DESCRIPTION
    }

    fn parameters_schema(&self) -> Value {
        parameters_contract()
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let effective_policy = crate::tools::effective_autonomy::call_policy(&self.policy);
        if !effective_policy.can_act() {
            return Ok(denied_result("Action blocked: autonomy is read-only"));
        }

        let message_body = args
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Missing 'message' parameter"))?
            .to_owned();

        let title = args.get("title").and_then(Value::as_str).map(str::to_owned);
        let priority = match args.get("priority").and_then(Value::as_i64) {
            Some(level) if PRIORITY_BOUNDS.contains(&level) => Some(level),
            Some(out_of_range) => {
                return Ok(denied_result(format!(
                    "Invalid 'priority': {out_of_range}. Expected integer in range -2..=2"
                )));
            }
            None => None,
        };
        let sound = args.get("sound").and_then(Value::as_str).map(str::to_owned);

        let operation = op_id::op_id(TOOL_NAME, "notify", &[]);
        let grant = ApprovalGrant::from_runtime_args(TOOL_NAME, &args);
        if let Err(denial) = SideEffectGate::new(&effective_policy).authorize_resource_operation(
            TOOL_NAME,
            &operation,
            ResourceRiskLevel::High,
            grant.as_ref(),
        ) {
            return Ok(denied_result(denial));
        }

        let (api_token, recipient_key) = read_workspace_credentials(&self.workspace_root).await?;
        send_pushover_message(
            api_token,
            recipient_key,
            NotificationPayload {
                message: message_body,
                title,
                priority,
                sound,
            },
        )
        .await
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        TOOL_CATEGORIES
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
