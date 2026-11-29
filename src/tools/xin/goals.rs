//! Goal actions of the `xin` tool.

use super::format::format_goal;
use super::{XinLineageScope, XinTool, named_subject_matches, parse_xin_lineage_scope, tool_error};
use crate::config::Config;
use crate::cron::ScheduledDeliver;
use crate::tools::traits::ToolResult;
use crate::xin::store;
use crate::xin::types::{JobOrigin, NewXinGoal, TaskKind, TaskPriority};
use serde_json::json;

impl XinTool {
    pub(super) fn execute_goal_action(
        &self,
        action: &str,
        cfg: &Config,
        args: &serde_json::Value,
        caller_scope: &XinLineageScope,
    ) -> anyhow::Result<ToolResult> {
        match action {
            "goal_list" => match store::list_goals(&cfg).map(|goals| {
                goals
                    .into_iter()
                    .filter(|goal| {
                        named_subject_matches(&cfg, &args, &goal.id)
                            && caller_scope
                                .owner_id
                                .as_deref()
                                .is_none_or(|owner| goal.owner_id.as_deref() == Some(owner))
                    })
                    .collect::<Vec<_>>()
            }) {
                Ok(goals) if goals.is_empty() => Ok(ToolResult {
                    success: true,
                    output: "No xin goals.".to_string(),
                    error: None,
                }),
                Ok(goals) => Ok(ToolResult {
                    success: true,
                    output: format!(
                        "Xin goals ({}):\n{}",
                        goals.len(),
                        goals.iter().map(format_goal).collect::<Vec<_>>().join("\n")
                    ),
                    error: None,
                }),
                Err(error) => Ok(tool_error(error.to_string())),
            },

            "goal_get" => {
                let Some(goal_id) = args
                    .get("goal_id")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                else {
                    return Ok(tool_error("Missing 'goal_id' parameter"));
                };
                match store::get_goal(&cfg, goal_id) {
                    Ok(goal) => {
                        let steps = store::list_steps(&cfg, goal_id)?;
                        Ok(ToolResult {
                            success: true,
                            output: serde_json::to_string_pretty(&json!({"goal": goal, "steps": steps}))?,
                            error: None,
                        })
                    }
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "goal_add" => {
                if let Some(r) = self.enforce_mutation(action, &cfg) {
                    return Ok(r);
                }
                let Some(name) = args
                    .get("name")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                else {
                    return Ok(tool_error("Missing 'name' parameter"));
                };
                let mut initial_steps = Vec::new();
                if let Some(steps) = args.get("steps").and_then(serde_json::Value::as_array) {
                    for step in steps {
                        initial_steps.push(self.build_step(step, &args)?);
                    }
                }
                let lineage = parse_xin_lineage_scope(&cfg, &args);
                let origin = JobOrigin::from_trusted_args(&args, lineage.owner_id.as_deref());
                let new = NewXinGoal {
                    owner_id: lineage.owner_id,
                    topic_id: lineage.topic_id,
                    parent_task_id: lineage.parent_task_id,
                    source_message_event_id: lineage.source_message_event_id,
                    origin_link: crate::xin::types::XinWorkLink::default(),
                    name: name.to_string(),
                    description: args
                        .get("description")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                    kind: TaskKind::User,
                    priority: TaskPriority::from_str_lossy(
                        args.get("priority")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("normal"),
                    ),
                    deliver: ScheduledDeliver::default(),
                    default_provider: None,
                    default_model: None,
                    initial_steps,
                };
                let creator = crate::tools::execution::creator_stamp_from_trusted_args(&args);
                match store::add_goal_with_creator_stamp(
                    &cfg,
                    &new,
                    &origin,
                    crate::cron::JobCreator::AgentTool,
                    &creator,
                ) {
                    Ok(goal) => Ok(ToolResult {
                        success: true,
                        output: serde_json::to_string_pretty(&goal)?,
                        error: None,
                    }),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "goal_pause" | "goal_resume" | "goal_cancel" | "goal_remove" => {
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
                let result = match action {
                    "goal_pause" => store::pause_goal(&cfg, goal_id).map(|_| ()),
                    "goal_resume" => store::resume_goal(&cfg, goal_id).map(|_| ()),
                    "goal_cancel" => store::cancel_goal(&cfg, goal_id).map(|_| ()),
                    "goal_remove" => store::remove_goal(&cfg, goal_id),
                    _ => Err(anyhow::anyhow!("Unsupported goal action '{action}'")),
                };
                match result {
                    Ok(()) => Ok(ToolResult {
                        success: true,
                        output: format!("{} xin goal {goal_id}", action.trim_start_matches("goal_")),
                        error: None,
                    }),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            other => Ok(tool_error(format!(
                "Unknown xin goal action '{other}'. Consult the xin tool action schema."
            ))),
        }
    }
}
