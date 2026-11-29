//! Step actions of the `xin` tool and the parsing of one step's arguments.

use super::format::format_step;
use super::{XinTool, tool_error};
use crate::config::Config;
use crate::security::policy::{ApprovalGrant, PERSISTED_APPROVAL_GRANT_TTL_SECS};
use crate::tools::traits::{Tool, ToolResult};
use crate::xin::store;
use crate::xin::types::{ExecutionMode, NewXinStep};

impl XinTool {
    pub(super) fn execute_step_action(
        &self,
        action: &str,
        cfg: &Config,
        args: &serde_json::Value,
    ) -> anyhow::Result<ToolResult> {
        match action {
            "step_list" => {
                let Some(goal_id) = args
                    .get("goal_id")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                else {
                    return Ok(tool_error("Missing 'goal_id' parameter"));
                };
                match store::list_steps(&cfg, goal_id) {
                    Ok(steps) if steps.is_empty() => Ok(ToolResult {
                        success: true,
                        output: format!("No xin steps for goal {goal_id}."),
                        error: None,
                    }),
                    Ok(steps) => Ok(ToolResult {
                        success: true,
                        output: format!(
                            "Xin steps ({goal_id}):\n{}",
                            steps.iter().map(format_step).collect::<Vec<_>>().join("\n")
                        ),
                        error: None,
                    }),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "step_get" => {
                let Some(step_id) = args
                    .get("step_id")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                else {
                    return Ok(tool_error("Missing 'step_id' parameter"));
                };
                match store::get_step(&cfg, step_id) {
                    Ok(step) => Ok(ToolResult {
                        success: true,
                        output: serde_json::to_string_pretty(&step)?,
                        error: None,
                    }),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "step_add" => {
                if let Some(r) = self.enforce_mutation(action, &cfg) {
                    return Ok(r);
                }
                let Some(goal_id) = args
                    .get("goal_id")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                else {
                    return Ok(tool_error("Missing 'goal_id' parameter"));
                };
                let step = self.build_step(&args, &args)?;
                let creator = crate::tools::execution::creator_stamp_from_trusted_args(&args);
                match store::add_step_with_creator_stamp(
                    &cfg,
                    goal_id,
                    &step,
                    crate::cron::JobCreator::AgentTool,
                    &creator,
                ) {
                    Ok(step) => Ok(ToolResult {
                        success: true,
                        output: serde_json::to_string_pretty(&step)?,
                        error: None,
                    }),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "step_retry" => {
                if let Some(r) = self.enforce_mutation(action, &cfg) {
                    return Ok(r);
                }
                let Some(step_id) = args
                    .get("step_id")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                else {
                    return Ok(tool_error("Missing 'step_id' parameter"));
                };
                match store::retry_step(&cfg, step_id) {
                    Ok(retry) => Ok(ToolResult {
                        success: true,
                        output: serde_json::to_string_pretty(&retry.step)?,
                        error: None,
                    }),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            other => Ok(tool_error(format!(
                "Unknown xin step action '{other}'. Consult the xin tool action schema."
            ))),
        }
    }
}

impl XinTool {
    pub(super) fn build_step(
        &self,
        args: &serde_json::Value,
        approval_args: &serde_json::Value,
    ) -> anyhow::Result<NewXinStep> {
        let name = args
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Missing step 'name'"))?
            .to_string();
        let payload = args
            .get("payload")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Missing step 'payload'"))?
            .to_string();
        let execution_mode = match args
            .get("execution_mode")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("agent_session")
        {
            "agent_session" => ExecutionMode::AgentSession,
            "shell" => ExecutionMode::Shell,
            other => anyhow::bail!("Unsupported user step execution_mode '{other}'"),
        };
        let approval_grant_json = if execution_mode == ExecutionMode::Shell {
            let approval = ApprovalGrant::from_runtime_args(self.name(), approval_args);
            ApprovalGrant::persisted_runner_grant(
                "xin_runner",
                &payload,
                approval.as_ref(),
                PERSISTED_APPROVAL_GRANT_TTL_SECS,
            )
            .map(|grant| serde_json::to_string(&grant))
            .transpose()?
        } else {
            None
        };
        Ok(NewXinStep {
            // No key and no `depends_on`: the step depends on the step created
            // just before it.
            key: None,
            depends_on: None,
            name,
            description: args
                .get("description")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            execution_mode,
            payload,
            max_attempts: None,
            retry_backoff_secs: None,
            provider: None,
            model: None,
            approval_grant_json,
            lease_ttl_secs: args
                .get("lease_ttl_secs")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        })
    }
}
