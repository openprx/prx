//! The agent form of the `once` action.
//!
//! `once` creates a shell one-shot from `command`, or an agent one-shot when
//! the call asks for one (`job_type` 'agent', a non-empty `prompt`, or a
//! `payload.kind` of 'agentTurn'/'systemEvent'). The agent form computes the
//! run time as the shell form does and hands the job to `add`, so agent jobs
//! have one creation path: the same prompt resolution, conversation delivery
//! default and result line.

use super::CronTool;
use crate::config::Config;
use crate::cron;
use crate::tools::traits::ToolResult;
use chrono::{DateTime, Utc};
use serde_json::json;
use std::sync::Arc;

/// Error for a `once` call that names neither kind of job.
pub(super) const ONCE_NEEDS_WORK: &str = "once needs 'command' (shell job) or 'prompt' / payload (agent job)";

/// Error for a `once` call without exactly one run time.
pub(super) const ONCE_NEEDS_ONE_TIME: &str = "'once' requires exactly one of 'delay' or 'run_at'";

/// Whether a `once` call asks for an agent job rather than a shell job.
pub(super) fn requests_agent_job(args: &serde_json::Value) -> bool {
    let agent_type = args.get("job_type").and_then(serde_json::Value::as_str) == Some("agent");
    let has_prompt = args
        .get("prompt")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|prompt| !prompt.trim().is_empty());
    let agent_payload = matches!(
        args.get("payload")
            .and_then(|payload| payload.get("kind"))
            .and_then(serde_json::Value::as_str),
        Some("agentTurn" | "systemEvent")
    );
    agent_type || has_prompt || agent_payload
}

const fn failure(message: String) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(message),
    }
}

/// The run time of a `once` call: now plus `delay`, or `run_at`.
fn run_time(args: &serde_json::Value) -> Result<DateTime<Utc>, String> {
    let delay = args.get("delay").and_then(serde_json::Value::as_str);
    let run_at = args.get("run_at").and_then(serde_json::Value::as_str);
    match (delay, run_at) {
        (Some(delay), None) => cron::parse_delay(delay)
            .map(|duration| Utc::now() + duration)
            .map_err(|error| error.to_string()),
        (None, Some(at)) => DateTime::parse_from_rfc3339(at)
            .map(|at| at.with_timezone(&Utc))
            .map_err(|error| format!("Invalid run_at timestamp: {error}")),
        _ => Err(ONCE_NEEDS_ONE_TIME.to_string()),
    }
}

impl CronTool {
    /// Create an agent one-shot from a `once` call through `add`.
    ///
    /// The call's own fields (`prompt`, `payload`, `deliver`, `delivery`,
    /// `name`, `model`, `session_target`, `context` and the runtime scope) are
    /// passed on unchanged; the schedule becomes `{kind:'at'}` at the run
    /// time, the job type agent, and `delete_after_run` defaults to `true`
    /// unless `delete_after_run: false` is set. A `command` given as well is
    /// not used, and the result says so.
    pub(super) fn handle_once_agent(&self, cfg: &Arc<Config>, args: &serde_json::Value) -> anyhow::Result<ToolResult> {
        let delete_after_run = match args.get("delete_after_run") {
            None | Some(serde_json::Value::Null) => true,
            Some(serde_json::Value::Bool(v)) => *v,
            Some(_) => return Ok(failure("'delete_after_run' must be a boolean".to_string())),
        };
        let at = match run_time(args) {
            Ok(at) => at,
            Err(message) => return Ok(failure(message)),
        };
        let command_ignored = args
            .get("command")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|command| !command.trim().is_empty());
        let mut add_args = args.clone();
        if let Some(fields) = add_args.as_object_mut() {
            for key in ["command", "delay", "run_at", "expression"] {
                fields.remove(key);
            }
            fields.insert("schedule".to_string(), json!({"kind": "at", "at": at.to_rfc3339()}));
            fields.insert("job_type".to_string(), json!("agent"));
            fields.insert("delete_after_run".to_string(), json!(delete_after_run));
        }
        let mut result = self.handle_add(cfg, &add_args)?;
        if result.success && command_ignored {
            let clause = " (command ignored for an agent job)";
            match result.output.find('\n') {
                Some(line_end) => result.output.insert_str(line_end, clause),
                None => result.output.push_str(clause),
            }
        }
        Ok(result)
    }
}
