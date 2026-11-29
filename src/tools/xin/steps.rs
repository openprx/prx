//! Step actions of the `xin` tool, the step-run listing, and the parsing of
//! one step's arguments.

use super::format::{single_step_view, step_views};
use super::{XinTool, tool_error};
use crate::config::Config;
use crate::security::policy::{ApprovalGrant, PERSISTED_APPROVAL_GRANT_TTL_SECS};
use crate::tools::traits::{Tool, ToolResult};
use crate::xin::store;
use crate::xin::types::{ExecutionMode, NewXinStep, XinStep};
use serde_json::{Value, json};

impl XinTool {
    pub(super) fn execute_step_action(
        &self,
        action: &str,
        cfg: &Config,
        args: &serde_json::Value,
    ) -> anyhow::Result<ToolResult> {
        match action {
            "step_list" => {
                let Some(goal_id) = non_blank(args, "goal_id") else {
                    return Ok(tool_error("Missing 'goal_id' parameter"));
                };
                match store::list_steps(cfg, goal_id) {
                    Ok(steps) => json_result(&json!({ "steps": step_views(&steps) })),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "step_get" => {
                let Some(step_id) = non_blank(args, "step_id") else {
                    return Ok(tool_error("Missing 'step_id' parameter"));
                };
                match store::get_step(cfg, step_id) {
                    Ok(step) => json_result(&step_in_goal(cfg, &step)?),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "runs" => {
                // `task_id` is routed to the task listing; here a step's own
                // attempts, or every attempt of a goal's steps.
                let runs = if let Some(step_id) = non_blank(args, "step_id") {
                    store::list_step_runs(cfg, step_id)
                } else if let Some(goal_id) = non_blank(args, "goal_id") {
                    store::list_goal_step_runs(cfg, goal_id)
                } else {
                    return Ok(tool_error("Missing 'task_id', 'goal_id' or 'step_id' parameter"));
                };
                match runs {
                    Ok(runs) => json_result(&json!({ "runs": runs })),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "step_add" => {
                if let Some(r) = self.enforce_mutation(action, cfg) {
                    return Ok(r);
                }
                let Some(goal_id) = non_blank(args, "goal_id") else {
                    return Ok(tool_error("Missing 'goal_id' parameter"));
                };
                let step = match self.build_step(args, args) {
                    Ok(step) => step,
                    Err(error) => return Ok(tool_error(error.to_string())),
                };
                let creator = crate::tools::execution::creator_stamp_from_trusted_args(args);
                match store::add_step_with_creator_stamp(
                    cfg,
                    goal_id,
                    &step,
                    crate::cron::JobCreator::AgentTool,
                    &creator,
                ) {
                    Ok(step) => json_result(&step_in_goal(cfg, &step)?),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "step_retry" => {
                if let Some(r) = self.enforce_mutation(action, cfg) {
                    return Ok(r);
                }
                let Some(step_id) = non_blank(args, "step_id") else {
                    return Ok(tool_error("Missing 'step_id' parameter"));
                };
                match store::retry_step(cfg, step_id) {
                    Ok(retry) => {
                        let mut view = step_in_goal(cfg, &retry.step)?;
                        if let Some(object) = view.as_object_mut() {
                            object.insert("reset".to_string(), json!(retry.reset));
                        }
                        json_result(&view)
                    }
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "step_skip" => {
                if let Some(r) = self.enforce_mutation(action, cfg) {
                    return Ok(r);
                }
                let Some(step_id) = non_blank(args, "step_id") else {
                    return Ok(tool_error("Missing 'step_id' parameter"));
                };
                match store::skip_step(cfg, step_id) {
                    Ok(step) => json_result(&step_in_goal(cfg, &step)?),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "step_remove" => {
                if let Some(r) = self.enforce_mutation(action, cfg) {
                    return Ok(r);
                }
                let Some(step_id) = non_blank(args, "step_id") else {
                    return Ok(tool_error("Missing 'step_id' parameter"));
                };
                match store::remove_step(cfg, step_id) {
                    Ok(()) => json_result(&json!({ "id": step_id, "removed": true })),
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
    /// Parse one step from `args` (a `steps` item, or the top-level arguments
    /// of `step_add`). A wrong type is an error, never a silent default.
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
        let max_attempts = optional_u64(args, "max_attempts")?
            .map(|value| {
                u32::try_from(value)
                    .ok()
                    .filter(|value| *value >= 1)
                    .ok_or_else(|| anyhow::anyhow!("Step 'max_attempts' must be an integer from 1 to {}", u32::MAX))
            })
            .transpose()?;
        Ok(NewXinStep {
            // The store validates the key and resolves the dependencies; with
            // `depends_on` absent the step depends on the step created just
            // before it, and `[]` means no dependency.
            key: optional_string(args, "key")?.map(str::to_string),
            depends_on: optional_keys(args)?,
            name,
            description: args
                .get("description")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            execution_mode,
            payload,
            max_attempts,
            retry_backoff_secs: optional_u64(args, "retry_backoff_secs")?,
            provider: optional_string(args, "provider")?
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            model: optional_string(args, "model")?
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            approval_grant_json,
            lease_ttl_secs: optional_u64(args, "lease_ttl_secs")?.unwrap_or(0),
        })
    }
}

/// One step's object, read against the other steps of its goal (dependency
/// keys and `blocked` need the whole goal).
fn step_in_goal(cfg: &Config, step: &XinStep) -> anyhow::Result<Value> {
    let steps = store::list_steps(cfg, &step.goal_id)?;
    Ok(single_step_view(&steps, step))
}

pub(super) fn json_result(value: &Value) -> anyhow::Result<ToolResult> {
    Ok(ToolResult {
        success: true,
        output: serde_json::to_string_pretty(value)?,
        error: None,
    })
}

pub(super) fn non_blank<'a>(args: &'a serde_json::Value, name: &str) -> Option<&'a str> {
    args.get(name)
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

fn optional_string<'a>(args: &'a serde_json::Value, name: &str) -> anyhow::Result<Option<&'a str>> {
    match args.get(name) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => anyhow::bail!("Step '{name}' must be a string"),
    }
}

fn optional_u64(args: &serde_json::Value, name: &str) -> anyhow::Result<Option<u64>> {
    match args.get(name) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("Step '{name}' must be a non-negative integer")),
    }
}

/// `depends_on`: absent is `None` (the default dependency), an array of keys
/// is `Some` (possibly empty).
fn optional_keys(args: &serde_json::Value) -> anyhow::Result<Option<Vec<String>>> {
    match args.get("depends_on") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Array(keys)) => keys
            .iter()
            .map(|key| {
                key.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| anyhow::anyhow!("Step 'depends_on' must list step keys as strings"))
            })
            .collect::<anyhow::Result<Vec<_>>>()
            .map(Some),
        Some(_) => anyhow::bail!("Step 'depends_on' must be an array of step keys"),
    }
}
