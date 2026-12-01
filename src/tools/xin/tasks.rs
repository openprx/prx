//! Task actions of the `xin` tool and the subsystem status.

use super::format::{format_run, format_task_detail, format_task_event, format_task_line};
use super::{
    XinLineageScope, XinTool, named_subject_matches, parse_context_arg, parse_deliver_arg, parse_xin_lineage_scope,
    tool_error,
};
use crate::config::Config;
use crate::cron::{ScheduledContext, ScheduledDeliver};
use crate::security::policy::{ApprovalGrant, PERSISTED_APPROVAL_GRANT_TTL_SECS};
use crate::tools::traits::{Tool, ToolResult};
use crate::xin::store;
use crate::xin::types::{
    ExecutionMode, GoalStatus, JobOrigin, NewXinTask, StepStatus, TaskKind, TaskPriority, TaskStatus, XinTaskPatch,
};
use serde_json::json;

impl XinTool {
    pub(super) async fn execute_task_action(
        &self,
        action: &str,
        cfg: &Config,
        args: &serde_json::Value,
        caller_scope: &XinLineageScope,
    ) -> anyhow::Result<ToolResult> {
        match action {
            // ── Read-only ──────────────────────────────────────────────
            "list" => {
                if let Some(r) = self.check_enabled(cfg) {
                    return Ok(r);
                }
                match store::list_tasks(cfg) {
                    Ok(tasks) => {
                        let tasks = tasks
                            .into_iter()
                            .filter(|task| {
                                named_subject_matches(cfg, args, &task.id)
                                    && caller_scope
                                        .owner_id
                                        .as_deref()
                                        .is_none_or(|owner| task.owner_id.as_deref() == Some(owner))
                            })
                            .collect::<Vec<_>>();
                        if tasks.is_empty() {
                            return Ok(ToolResult {
                                success: true,
                                output: "No xin tasks.".to_string(),
                                error: None,
                            });
                        }
                        let lines: Vec<String> = tasks.iter().map(format_task_line).collect();
                        Ok(ToolResult {
                            success: true,
                            output: format!("Xin tasks ({}):\n{}", tasks.len(), lines.join("\n")),
                            error: None,
                        })
                    }
                    Err(e) => Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(e.to_string()),
                    }),
                }
            }

            "get" => {
                if let Some(r) = self.check_enabled(cfg) {
                    return Ok(r);
                }
                let task_id = match args.get("task_id").and_then(|v| v.as_str()) {
                    Some(v) if !v.trim().is_empty() => v,
                    _ => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some("Missing 'task_id' parameter".to_string()),
                        });
                    }
                };
                match store::get_task(cfg, task_id) {
                    Ok(task) => Ok(ToolResult {
                        success: true,
                        output: format_task_detail(&task),
                        error: None,
                    }),
                    Err(e) => Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(e.to_string()),
                    }),
                }
            }

            "events" => {
                if let Some(r) = self.check_enabled(cfg) {
                    return Ok(r);
                }
                let task_id = match args.get("task_id").and_then(|v| v.as_str()) {
                    Some(v) if !v.trim().is_empty() => v,
                    _ => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some("Missing 'task_id' parameter".to_string()),
                        });
                    }
                };
                match store::list_task_events(cfg, task_id) {
                    Ok(events) if events.is_empty() => Ok(ToolResult {
                        success: true,
                        output: format!("No xin task events for {task_id}."),
                        error: None,
                    }),
                    Ok(events) => {
                        let lines = events.iter().map(format_task_event).collect::<Vec<_>>();
                        Ok(ToolResult {
                            success: true,
                            output: format!("Xin task events ({task_id}):\n{}", lines.join("\n")),
                            error: None,
                        })
                    }
                    Err(e) => Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(e.to_string()),
                    }),
                }
            }

            "runs" => {
                if let Some(r) = self.check_enabled(cfg) {
                    return Ok(r);
                }
                let Some(task_id) = args
                    .get("task_id")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                else {
                    return Ok(tool_error("Missing 'task_id' parameter"));
                };
                let limit = args.get("limit").and_then(serde_json::Value::as_u64).unwrap_or(20) as usize;
                match store::list_runs(cfg, task_id, limit) {
                    Ok(runs) if runs.is_empty() => Ok(ToolResult {
                        success: true,
                        output: format!("No xin runs for {task_id}."),
                        error: None,
                    }),
                    Ok(runs) => Ok(ToolResult {
                        success: true,
                        output: format!(
                            "Xin runs ({task_id}, newest first):\n{}",
                            runs.iter().map(format_run).collect::<Vec<_>>().join("\n")
                        ),
                        error: None,
                    }),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "status" => {
                if let Some(r) = self.check_enabled(cfg) {
                    return Ok(r);
                }
                let tasks = match store::list_tasks(cfg) {
                    Ok(tasks) => tasks
                        .into_iter()
                        .filter(|task| {
                            named_subject_matches(cfg, args, &task.id)
                                && caller_scope
                                    .owner_id
                                    .as_deref()
                                    .is_none_or(|owner| task.owner_id.as_deref() == Some(owner))
                        })
                        .collect::<Vec<_>>(),
                    Err(e) => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!("Failed to query xin tasks: {e}")),
                        });
                    }
                };
                let active = tasks.iter().filter(|t| t.enabled).count();
                let cancelled = tasks.iter().filter(|t| t.status == TaskStatus::Cancelled).count();
                let paused = tasks
                    .iter()
                    .filter(|t| !t.enabled && t.status != TaskStatus::Cancelled)
                    .count();
                let system = tasks.iter().filter(|t| t.kind == TaskKind::System).count();
                let user = tasks.iter().filter(|t| t.kind == TaskKind::User).count();
                let goals = match store::list_goals(cfg) {
                    Ok(goals) => goals
                        .into_iter()
                        .filter(|goal| {
                            caller_scope
                                .owner_id
                                .as_deref()
                                .is_none_or(|owner| goal.owner_id.as_deref() == Some(owner))
                        })
                        .collect::<Vec<_>>(),
                    Err(e) => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!("Failed to query xin goals: {e}")),
                        });
                    }
                };
                let goals_active = goals
                    .iter()
                    .filter(|goal| goal.enabled && matches!(goal.status, GoalStatus::Pending | GoalStatus::Running))
                    .count();
                let goals_completed = goals.iter().filter(|goal| goal.status == GoalStatus::Completed).count();
                let goals_failed = goals.iter().filter(|goal| goal.status == GoalStatus::Failed).count();
                let goals_cancelled = goals.iter().filter(|goal| goal.status == GoalStatus::Cancelled).count();
                let goals_paused = goals.iter().filter(|goal| !goal.enabled).count();
                let mut steps_total = 0_usize;
                let mut steps_waiting = 0_usize;
                let mut steps_blocked = 0_usize;
                let mut steps_running = 0_usize;
                let mut steps_completed = 0_usize;
                let mut steps_failed = 0_usize;
                for goal in &goals {
                    let steps = match store::list_steps(cfg, &goal.id) {
                        Ok(steps) => steps,
                        Err(e) => {
                            return Ok(ToolResult {
                                success: false,
                                output: String::new(),
                                error: Some(format!("Failed to query steps for xin goal {}: {e}", goal.id)),
                            });
                        }
                    };
                    steps_total += steps.len();
                    let blocked = store::blocked_step_ids(&steps);
                    for step in &steps {
                        match step.status {
                            StepStatus::Pending | StepStatus::Stale if blocked.contains(&step.id) => steps_blocked += 1,
                            StepStatus::Pending | StepStatus::Stale => steps_waiting += 1,
                            StepStatus::Claimed | StepStatus::Running => steps_running += 1,
                            StepStatus::Completed | StepStatus::Skipped => steps_completed += 1,
                            StepStatus::Failed => steps_failed += 1,
                        }
                    }
                }

                Ok(ToolResult {
                    success: true,
                    output: format!(
                        "Xin Status\n\
                         ──────────\n\
                         Interval:    {} min\n\
                         Tasks:       {} total ({active} active, {paused} paused, {cancelled} cancelled)\n\
                         By kind:     {system} system, {user} user\n\
                         Goals:       {} total ({goals_active} active, {goals_completed} completed, {goals_failed} failed, {goals_cancelled} cancelled, {goals_paused} paused)\n\
                         Steps:       {steps_total} total ({steps_waiting} waiting, {steps_blocked} blocked, {steps_running} running, {steps_completed} completed, {steps_failed} failed)\n\
                         Concurrency: unbounded\n\
                         Evolution:   integrated",
                        cfg.xin.interval_minutes,
                        tasks.len(),
                        goals.len(),
                    ),
                    error: None,
                })
            }

            // ── Mutating ──────────────────────────────────────────────
            "add" => {
                if let Some(r) = self.enforce_mutation(action, cfg) {
                    return Ok(r);
                }
                let name = match args.get("name").and_then(|v| v.as_str()) {
                    Some(v) if !v.trim().is_empty() => v.to_string(),
                    _ => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some("Missing 'name' parameter".to_string()),
                        });
                    }
                };
                let payload = match args.get("payload").and_then(|v| v.as_str()) {
                    Some(v) if !v.trim().is_empty() => v.to_string(),
                    _ => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some("Missing 'payload' parameter".to_string()),
                        });
                    }
                };
                let description = args.get("description").and_then(|v| v.as_str()).map(String::from);
                let execution_mode = match args
                    .get("execution_mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("agent_session")
                {
                    "shell" => ExecutionMode::Shell,
                    _ => ExecutionMode::AgentSession,
                };
                let approval_grant = ApprovalGrant::from_runtime_args(self.name(), args);
                let approval_grant_json = if matches!(execution_mode, ExecutionMode::Shell) {
                    ApprovalGrant::persisted_runner_grant(
                        "xin_runner",
                        &payload,
                        approval_grant.as_ref(),
                        PERSISTED_APPROVAL_GRANT_TTL_SECS,
                    )
                    .map(|grant| serde_json::to_string(&grant))
                    .transpose()?
                } else {
                    None
                };
                let priority =
                    TaskPriority::from_str_lossy(args.get("priority").and_then(|v| v.as_str()).unwrap_or("normal"));
                let recurring = args.get("recurring").and_then(|v| v.as_bool()).unwrap_or(false);
                let interval_secs = args.get("interval_secs").and_then(|v| v.as_u64()).unwrap_or(0);
                let lineage_scope = parse_xin_lineage_scope(cfg, args);
                let context = match parse_context_arg(args) {
                    Ok(context) => context.unwrap_or_default(),
                    Err(refused) => return Ok(refused),
                };
                // A one-off agent task an agent creates from a session reports back
                // into that session (K-R3b); every other task defaults to a note.
                let deliver = match parse_deliver_arg(args) {
                    Ok(Some(deliver)) => deliver,
                    Ok(None)
                        if !recurring
                            && execution_mode == ExecutionMode::AgentSession
                            && lineage_scope.source_message_event_id.is_some() =>
                    {
                        ScheduledDeliver::Message
                    }
                    Ok(None) => ScheduledDeliver::Note,
                    Err(refused) => return Ok(refused),
                };

                // 0 means "no interval": a recurring task names one.
                if recurring && interval_secs == 0 {
                    return Ok(tool_error("Recurring tasks require interval_secs >= 1"));
                }
                let origin_link = lineage_scope.work_link();

                let origin = JobOrigin::from_trusted_args(args, lineage_scope.owner_id.as_deref());
                let new = NewXinTask {
                    owner_id: lineage_scope.owner_id,
                    topic_id: lineage_scope.topic_id,
                    parent_task_id: lineage_scope.parent_task_id,
                    source_message_event_id: lineage_scope.source_message_event_id,
                    name,
                    description,
                    kind: TaskKind::User,
                    priority,
                    execution_mode,
                    payload,
                    recurring,
                    interval_secs,
                    approval_grant_json,
                };

                let creator = crate::tools::execution::creator_stamp_from_trusted_args(args);
                match store::add_task_with_stored_options(
                    cfg,
                    &new,
                    &origin,
                    crate::cron::JobCreator::AgentTool,
                    &creator,
                    context,
                    deliver,
                    &origin_link,
                ) {
                    Ok(task) => {
                        let mut context_note = String::new();
                        if context == ScheduledContext::Fresh {
                            context_note.push_str(", context: fresh");
                        }
                        if deliver != ScheduledDeliver::Note {
                            context_note.push_str(", deliver: ");
                            context_note.push_str(deliver.as_str());
                        }
                        Ok(ToolResult {
                            success: true,
                            output: format!("Created xin task: {} ({}){}", task.id, task.name, context_note),
                            error: None,
                        })
                    }
                    Err(e) => Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(e.to_string()),
                    }),
                }
            }

            "update" => {
                if let Some(r) = self.enforce_mutation(action, cfg) {
                    return Ok(r);
                }
                let Some(task_id) = args
                    .get("task_id")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                else {
                    return Ok(tool_error("Missing 'task_id' parameter"));
                };
                let existing = match store::get_task(cfg, task_id) {
                    Ok(task) => task,
                    Err(error) => return Ok(tool_error(error.to_string())),
                };
                let context = match parse_context_arg(args) {
                    Ok(context) => context,
                    Err(refused) => return Ok(refused),
                };
                let deliver = match parse_deliver_arg(args) {
                    Ok(deliver) => deliver,
                    Err(refused) => return Ok(refused),
                };
                let payload = args
                    .get("payload")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
                let approval_grant_json = if payload.is_some() && existing.execution_mode == ExecutionMode::Shell {
                    let approval = ApprovalGrant::from_runtime_args(self.name(), args);
                    ApprovalGrant::persisted_runner_grant(
                        "xin_runner",
                        payload.as_deref().unwrap_or_default(),
                        approval.as_ref(),
                        PERSISTED_APPROVAL_GRANT_TTL_SECS,
                    )
                    .map(|grant| serde_json::to_string(&grant))
                    .transpose()?
                } else {
                    None
                };
                let patch = XinTaskPatch {
                    name: args.get("name").and_then(serde_json::Value::as_str).map(str::to_string),
                    description: args
                        .get("description")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                    priority: args
                        .get("priority")
                        .and_then(serde_json::Value::as_str)
                        .map(TaskPriority::from_str_lossy),
                    payload,
                    interval_secs: args.get("interval_secs").and_then(serde_json::Value::as_u64),
                    context,
                    deliver,
                    approval_grant_json,
                    // A payload rewrite re-records this call's level and agent.
                    creator: Some(crate::tools::execution::creator_stamp_from_trusted_args(args)),
                    ..XinTaskPatch::default()
                };
                if patch.name.is_none()
                    && patch.description.is_none()
                    && patch.priority.is_none()
                    && patch.payload.is_none()
                    && patch.interval_secs.is_none()
                    && patch.context.is_none()
                    && patch.deliver.is_none()
                {
                    return Ok(tool_error(
                        "At least one of name, description, priority, payload, interval_secs, context, or deliver is required",
                    ));
                }
                if existing.recurring && patch.interval_secs == Some(0) {
                    return Ok(tool_error("Recurring tasks require interval_secs >= 1"));
                }
                match store::update_task(cfg, task_id, &patch) {
                    Ok(task) => Ok(ToolResult {
                        success: true,
                        output: format!("Updated xin task: {} ({})", task.id, task.name),
                        error: None,
                    }),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            "run" => {
                if let Some(r) = self.enforce_mutation(action, cfg) {
                    return Ok(r);
                }
                let Some(task_id) = args
                    .get("task_id")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                else {
                    return Ok(tool_error("Missing 'task_id' parameter"));
                };
                match crate::xin::runner::run_task_now(cfg, &self.security, task_id).await {
                    Ok(run) if run.state == crate::xin::runner::XinManualRunState::AlreadyRunning => Ok(ToolResult {
                        success: true,
                        output: serde_json::to_string_pretty(&json!({
                            "task_id": run.task_id,
                            "status": "running",
                            "reason": run.output,
                        }))?,
                        error: None,
                    }),
                    Ok(run) => Ok(ToolResult {
                        success: run.success,
                        output: serde_json::to_string_pretty(&json!({
                            "task_id": run.task_id,
                            "status": if run.success { "ok" } else { "error" },
                            "output": run.output,
                        }))?,
                        error: (!run.success).then(|| "xin task execution failed".to_string()),
                    }),
                    // The reason goes in the result as well as the error.
                    Err(error) => Ok(ToolResult {
                        success: false,
                        output: serde_json::to_string_pretty(&json!({
                            "task_id": task_id,
                            "status": "error",
                            "reason": error.to_string(),
                        }))?,
                        error: Some(error.to_string()),
                    }),
                }
            }

            "remove" => {
                if let Some(r) = self.enforce_mutation(action, cfg) {
                    return Ok(r);
                }
                let task_id = match args.get("task_id").and_then(|v| v.as_str()) {
                    Some(v) if !v.trim().is_empty() => v,
                    _ => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some("Missing 'task_id' parameter".to_string()),
                        });
                    }
                };
                match store::remove_task(cfg, task_id) {
                    Ok(()) => Ok(ToolResult {
                        success: true,
                        output: format!("Removed xin task {task_id}"),
                        error: None,
                    }),
                    Err(e) => Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(e.to_string()),
                    }),
                }
            }

            "pause" => {
                if let Some(r) = self.enforce_mutation(action, cfg) {
                    return Ok(r);
                }
                let task_id = match args.get("task_id").and_then(|v| v.as_str()) {
                    Some(v) if !v.trim().is_empty() => v,
                    _ => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some("Missing 'task_id' parameter".to_string()),
                        });
                    }
                };
                match store::pause_task(cfg, task_id) {
                    Ok(_) => Ok(ToolResult {
                        success: true,
                        output: format!("Paused xin task {task_id}"),
                        error: None,
                    }),
                    Err(e) => Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(e.to_string()),
                    }),
                }
            }

            "resume" => {
                if let Some(r) = self.enforce_mutation(action, cfg) {
                    return Ok(r);
                }
                let task_id = match args.get("task_id").and_then(|v| v.as_str()) {
                    Some(v) if !v.trim().is_empty() => v,
                    _ => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some("Missing 'task_id' parameter".to_string()),
                        });
                    }
                };
                match store::resume_task(cfg, task_id) {
                    Ok(_) => Ok(ToolResult {
                        success: true,
                        output: format!("Resumed xin task {task_id}"),
                        error: None,
                    }),
                    Err(e) => Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(e.to_string()),
                    }),
                }
            }

            "cancel" => {
                if let Some(r) = self.enforce_mutation(action, cfg) {
                    return Ok(r);
                }
                let Some(task_id) = args
                    .get("task_id")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                else {
                    return Ok(tool_error("Missing 'task_id' parameter"));
                };
                match store::cancel_task(cfg, task_id) {
                    Ok(_) => Ok(ToolResult {
                        success: true,
                        output: format!("Cancelled xin task {task_id}"),
                        error: None,
                    }),
                    Err(error) => Ok(tool_error(error.to_string())),
                }
            }

            other => Ok(tool_error(format!(
                "Unknown xin task action '{other}'. Consult the xin tool action schema."
            ))),
        }
    }
}
