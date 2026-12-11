//! LLM tool for the Xin autonomous task heartbeat engine.
//!
//! Task actions:
//!  - list / get — list the caller's tasks / show one
//!  - add / update / remove — create, change or delete a user task
//!  - pause / resume / cancel / run — control a task; `run` executes it now
//!  - runs — a task's run history, or with `goal_id` / `step_id` the step attempts
//!  - events — lifecycle events of a task or goal
//!  - status — tasks, goals and steps by state (including blocked steps)
//!
//! Goal actions (a goal is a dependency graph of steps):
//!  - goal_add — create a goal with all its steps and dependencies in one call
//!  - goal_list / goal_get — list goals / show one with its steps
//!  - goal_pause / goal_resume / goal_cancel / goal_remove — control a goal
//!  - goal_run — clear the retry wait of every pending step
//!
//! Step actions:
//!  - step_add / step_list / step_get — add, list and show steps
//!  - step_retry — reset a step and everything that depends on it
//!  - step_skip / step_remove — mark a step satisfied / delete it

mod format;
mod goals;
mod schema;
mod steps;
mod tasks;

use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::config::{Config, SharedConfig};
use crate::cron::{ScheduledContext, ScheduledDeliver};
use crate::security::SecurityPolicy;
use crate::xin::store;
use crate::xin::types::XinWorkLink;
use async_trait::async_trait;
use std::sync::Arc;

pub struct XinTool {
    config: SharedConfig,
    security: Arc<SecurityPolicy>,
}

impl XinTool {
    pub const fn new(config: SharedConfig, security: Arc<SecurityPolicy>) -> Self {
        Self { config, security }
    }

    const fn check_enabled(&self, _cfg: &Config) -> Option<ToolResult> {
        None
    }

    fn enforce_mutation(&self, action: &str, cfg: &Config) -> Option<ToolResult> {
        if let Some(r) = self.check_enabled(cfg) {
            return Some(r);
        }
        if !crate::tools::effective_autonomy::call_policy(&self.security).can_act() {
            return Some(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("Security policy: read-only mode, cannot perform '{action}'")),
            });
        }
        None
    }

    fn enforce_owner_scope(&self, cfg: &Config, args: &serde_json::Value, action: &str) -> Option<ToolResult> {
        for key in ["task_id", "goal_id", "step_id"] {
            if let Some(id) = non_blank_str(args, key)
                && !named_subject_matches(cfg, args, id)
            {
                return Some(tool_error("Xin subject not found in the caller's agent scope"));
            }
        }
        let scope = parse_xin_lineage_scope(cfg, args);
        let Some(expected_owner) = scope.owner_id.as_deref() else {
            return None;
        };
        let not_owned = |owner_id: Option<&str>| owner_id != Some(expected_owner);
        let task_denied = |id: &str| store::get_task(cfg, id).map_or(true, |task| not_owned(task.owner_id.as_deref()));
        let goal_denied = |id: &str| store::get_goal(cfg, id).map_or(true, |goal| not_owned(goal.owner_id.as_deref()));
        let step_denied = |id: &str| store::get_step(cfg, id).map_or(true, |step| goal_denied(&step.goal_id));
        let named = |name: &str| non_blank_str(args, name);
        let denied = match action {
            "get" | "update" | "remove" | "pause" | "resume" | "cancel" | "run" => {
                named("task_id").is_some_and(task_denied)
            }
            "runs" => {
                named("task_id").is_some_and(task_denied)
                    || named("goal_id").is_some_and(goal_denied)
                    || named("step_id").is_some_and(step_denied)
            }
            "goal_get" | "goal_pause" | "goal_resume" | "goal_cancel" | "goal_remove" | "goal_run" | "step_list"
            | "step_add" => named("goal_id").is_some_and(goal_denied),
            "step_get" | "step_retry" | "step_skip" | "step_remove" => named("step_id").is_some_and(step_denied),
            "events" => named("task_id").is_some_and(|id| match store::get_task(cfg, id) {
                Ok(task) => not_owned(task.owner_id.as_deref()),
                Err(_) => goal_denied(id),
            }),
            _ => false,
        };
        denied.then(|| tool_error("Xin subject not found in the caller's owner scope"))
    }
}

pub(super) fn non_blank_str<'a>(args: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn named_subject_matches(config: &Config, args: &serde_json::Value, id: &str) -> bool {
    match crate::tools::execution::trusted_scope_read_partition(args) {
        Ok(Some(crate::memory::AgentPartition {
            key: crate::memory::PartitionKey::Named { name, incarnation },
            ..
        })) => store::task_creator(config, id).is_ok_and(|(_, stamp)| {
            stamp.agent.as_deref()
                == Some(crate::security::agent_level::creator_agent_named(name.as_str(), &incarnation).as_str())
        }),
        Ok(_) => true,
        Err(_) => false,
    }
}

fn tool_error(message: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(message.into()),
    }
}

/// Parses the optional `context` argument. An unknown value is refused before any write.
fn parse_context_arg(args: &serde_json::Value) -> Result<Option<ScheduledContext>, ToolResult> {
    args.get("context")
        .filter(|value| !value.is_null())
        .map_or(Ok(None), |value| {
            serde_json::from_value::<ScheduledContext>(value.clone())
                .map(Some)
                .map_err(|_| tool_error("Invalid context: use 'task' or 'fresh'"))
        })
}

/// Parses the optional `deliver` argument. An unknown value is refused before any write.
fn parse_deliver_arg(args: &serde_json::Value) -> Result<Option<ScheduledDeliver>, ToolResult> {
    args.get("deliver")
        .filter(|value| !value.is_null())
        .map_or(Ok(None), |value| {
            serde_json::from_value::<ScheduledDeliver>(value.clone())
                .map(Some)
                .map_err(|_| tool_error("Invalid deliver: use 'note', 'message' or 'none'"))
        })
}

#[derive(Debug, Clone, Default)]
struct XinLineageScope {
    owner_id: Option<String>,
    topic_id: Option<String>,
    parent_task_id: Option<String>,
    source_message_event_id: Option<String>,
    /// Session and run of the calling turn (runtime-authored `_prx_scope`).
    session_key: Option<String>,
    run_id: Option<String>,
}

impl XinLineageScope {
    /// The creating session and run recorded on new work: attribution only,
    /// never authority.
    fn work_link(&self) -> XinWorkLink {
        XinWorkLink {
            session_key: self.session_key.clone(),
            run_id: self.run_id.clone(),
        }
    }
}

fn scope_text(scope: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<String> {
    scope
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn parse_xin_lineage_scope(cfg: &Config, args: &serde_json::Value) -> XinLineageScope {
    let trusted = args
        .get("_prx_scope_vouched")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if !trusted {
        return XinLineageScope::default();
    }
    let Some(scope) = args.get("_prx_scope").and_then(serde_json::Value::as_object) else {
        return XinLineageScope::default();
    };
    let channel = scope
        .get("channel")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let sender = scope
        .get("sender")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let chat_id = scope
        .get("chat_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("xin");
    let explicit_owner_id = scope
        .get("owner_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let owner_id = explicit_owner_id.or_else(|| match (channel, sender) {
        (Some(channel), Some(sender)) => Some(
            crate::memory::principal::OwnerPrincipal::new(
                cfg.workspace_id().into_owned(),
                channel,
                sender,
                chat_id,
                vec![crate::memory::principal::Role::Anonymous],
            )
            .owner_id,
        ),
        _ => None,
    });
    XinLineageScope {
        owner_id,
        topic_id: scope
            .get("topic_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        parent_task_id: scope
            .get("task_id")
            .or_else(|| scope.get("parent_task_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        source_message_event_id: scope
            .get("message_event_id")
            .or_else(|| scope.get("source_message_event_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        session_key: scope_text(scope, "session_key"),
        run_id: scope_text(scope, "run_id"),
    }
}

#[async_trait]
impl Tool for XinTool {
    fn name(&self) -> &str {
        "xin"
    }

    fn description(&self) -> &str {
        "Xin autonomous task heartbeat engine: tasks and durable goal/step workflows, with execution \
         and history. Tasks: 'add', 'list', 'get', 'update', 'remove', 'pause', 'resume', 'cancel', \
         'run', 'runs', 'events', 'status'. Goals (dependency graphs of steps, created in one \
         'goal_add' call): 'goal_add', 'goal_list', 'goal_get', 'goal_pause', 'goal_resume', \
         'goal_cancel', 'goal_remove', 'goal_run'. Steps: 'step_add', 'step_list', 'step_get', \
         'step_retry', 'step_skip', 'step_remove'."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        crate::tools::schema::publish_flat_schema(self.execution_schema())
    }

    fn execution_parameters_schema(&self) -> Option<std::sync::Arc<serde_json::Value>> {
        Some(std::sync::Arc::clone(self.execution_schema()))
    }

    async fn execute(&self, mut args: serde_json::Value) -> anyhow::Result<ToolResult> {
        crate::tools::schema::validate_execution_contract(self.name(), self.execution_schema(), &mut args)?;
        let cfg = self.config.load_full();
        let action = match args.get("action").and_then(|v| v.as_str()) {
            Some(a) => a,
            None => {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some("Missing 'action' parameter".to_string()),
                });
            }
        };
        // The local-process operator (terminal UI, local-operator CLI tuple) sees and manages
        // every task and goal, as it does every cron job (R-CRON F-7). Its
        // own creations still record its lineage and origin below; managing
        // another principal's task never changes that task's origin.
        let local_operator = crate::tools::execution::scope_is_local_process_operator(&args);
        if !local_operator && let Some(denied) = self.enforce_owner_scope(&cfg, &args, action) {
            return Ok(denied);
        }
        let mut caller_scope = parse_xin_lineage_scope(&cfg, &args);
        if local_operator {
            caller_scope.owner_id = None;
        }

        match action {
            // `runs` without a non-blank task_id lists step attempts (of a step or a goal).
            "runs" if non_blank_str(&args, "task_id").is_none() => self.execute_step_action(action, &cfg, &args),
            "list" | "get" | "events" | "runs" | "status" | "add" | "update" | "run" | "remove" | "pause"
            | "resume" | "cancel" => self.execute_task_action(action, &cfg, &args, &caller_scope).await,
            "goal_list" | "goal_get" | "goal_add" | "goal_pause" | "goal_resume" | "goal_cancel" | "goal_remove"
            | "goal_run" => self.execute_goal_action(action, &cfg, &args, &caller_scope),
            "step_list" | "step_get" | "step_add" | "step_retry" | "step_skip" | "step_remove" => {
                self.execute_step_action(action, &cfg, &args)
            }
            other => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("Unknown action '{other}'. Consult the xin tool action schema.")),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::new_shared;
    use crate::tools::schema::validate_tool_arguments;
    use crate::xin::types::{TaskPriority, TaskStatus};
    use serde_json::json;
    use tempfile::TempDir;

    fn test_config(tmp: &TempDir) -> Config {
        Config {
            workspace_dir: tmp.path().join("workspace"),
            config_path: tmp.path().join("config.toml"),
            ..Config::default()
        }
    }

    /// See `cron`'s copy of this test: the contract is derived from the schema's
    /// own conditional-required clauses, so a compressed or rewritten
    /// description that stops naming its actions turns this red.
    #[tokio::test]
    async fn schema_names_every_action_in_the_parameters_it_requires() {
        let config = Config::default();
        let security = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
        let tool = XinTool::new(new_shared(config), security);
        crate::tools::schema::assert_flat_execution_contract(&tool, tool.execution_schema()).await;
        crate::tools::schema::action_contract::assert_action_tool_contract(
            "xin",
            tool.description(),
            tool.execution_schema(),
        );
    }

    #[test]
    fn update_schema_requires_task_id_and_a_changed_field() {
        let config = Config::default();
        let security = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
        let tool = XinTool::new(new_shared(config), security);
        let schema = tool.execution_schema();

        assert!(
            !validate_tool_arguments(schema, &json!({"action": "update"})).is_empty(),
            "expected a non-empty value"
        );
        assert!(
            !validate_tool_arguments(schema, &json!({"action": "update", "task_id": "task-1"})).is_empty(),
            "expected a non-empty value"
        );
        assert!(
            validate_tool_arguments(
                schema,
                &json!({"action": "update", "task_id": "task-1", "priority": "high"})
            )
            .is_empty(),
            "expected an empty value"
        );
    }

    #[test]
    fn parse_xin_lineage_scope_derives_owner_and_parent_task() {
        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        let args = serde_json::json!({
            "_prx_scope_vouched": true,
            "_prx_scope": {
                "sender": "alice",
                "channel": "telegram",
                "chat_id": "chat-1",
                "topic_id": "topic-1",
                "task_id": "run-parent",
                "message_event_id": "msg-1"
            }
        });

        let scope = parse_xin_lineage_scope(&config, &args);
        let expected_owner = format!("owner:{}:telegram:alice", config.workspace_id());

        assert_eq!(scope.owner_id.as_deref(), Some(expected_owner.as_str()));
        assert_eq!(scope.topic_id.as_deref(), Some("topic-1"));
        assert_eq!(scope.parent_task_id.as_deref(), Some("run-parent"));
        assert_eq!(scope.source_message_event_id.as_deref(), Some("msg-1"));
    }

    #[test]
    fn parse_xin_lineage_scope_ignores_untrusted_scope() {
        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        let args = serde_json::json!({
            "_prx_scope_vouched": false,
            "_prx_scope": {
                "owner_id": "owner-forged",
                "topic_id": "topic-forged"
            }
        });

        let scope = parse_xin_lineage_scope(&config, &args);

        assert!(scope.owner_id.is_none());
        assert!(scope.topic_id.is_none());
    }

    #[tokio::test]
    async fn status_reports_tasks_goals_and_steps_separately() {
        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        std::fs::create_dir_all(&config.workspace_dir).unwrap();
        let security = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
        let tool = XinTool::new(new_shared(config), security);

        let result = tool.execute(json!({"action": "status"})).await.unwrap();

        assert!(result.success, "{:?}", result.error);
        assert!(result.output.contains("Tasks:       0 total"));
        assert!(result.output.contains("Goals:       0 total"));
        assert!(result.output.contains("Steps:       0 total"));
        assert!(result.output.contains("Concurrency: unbounded"));
    }

    #[tokio::test]
    async fn task_management_actions_are_connected_to_store() {
        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        std::fs::create_dir_all(&config.workspace_dir).unwrap();
        let security = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
        let tool = XinTool::new(new_shared(config.clone()), security);

        let added = tool
            .execute(json!({
                "action": "add",
                "name": "managed-task",
                "payload": "inspect health",
                "recurring": true,
                "interval_secs": 300
            }))
            .await
            .unwrap();
        assert!(added.success, "{:?}", added.error);
        let task = store::list_tasks(&config).unwrap().remove(0);

        let updated = tool
            .execute(json!({"action": "update", "task_id": task.id, "priority": "high"}))
            .await
            .unwrap();
        assert!(updated.success, "{:?}", updated.error);
        assert_eq!(store::get_task(&config, &task.id).unwrap().priority, TaskPriority::High);

        assert!(
            tool.execute(json!({"action": "pause", "task_id": task.id}))
                .await
                .unwrap()
                .success
        );
        assert!(!store::get_task(&config, &task.id).unwrap().enabled);
        assert!(
            tool.execute(json!({"action": "resume", "task_id": task.id}))
                .await
                .unwrap()
                .success
        );
        assert!(store::get_task(&config, &task.id).unwrap().enabled);

        let now = chrono::Utc::now();
        store::record_run(&config, &task.id, now, now, "ok", Some("observed"), 1).unwrap();
        let runs = tool
            .execute(json!({"action": "runs", "task_id": task.id}))
            .await
            .unwrap();
        assert!(runs.success);
        assert!(runs.output.contains("observed"));

        assert!(
            tool.execute(json!({"action": "cancel", "task_id": task.id}))
                .await
                .unwrap()
                .success
        );
        assert_eq!(
            store::get_task(&config, &task.id).unwrap().status,
            TaskStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn goal_and_step_management_actions_are_connected_to_store() {
        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        std::fs::create_dir_all(&config.workspace_dir).unwrap();
        let security = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
        let tool = XinTool::new(new_shared(config.clone()), security);

        let added = tool
            .execute(json!({
                "action": "goal_add",
                "name": "managed-goal",
                "steps": [{"name": "first", "payload": "do first"}]
            }))
            .await
            .unwrap();
        assert!(added.success, "{:?}", added.error);
        let goal = store::list_goals(&config).unwrap().remove(0);
        assert_eq!(store::list_steps(&config, &goal.id).unwrap().len(), 1);

        let step_added = tool
            .execute(json!({
                "action": "step_add",
                "goal_id": goal.id,
                "name": "second",
                "payload": "do second"
            }))
            .await
            .unwrap();
        assert!(step_added.success, "{:?}", step_added.error);
        assert_eq!(store::list_steps(&config, &goal.id).unwrap().len(), 2);

        for action in ["goal_pause", "goal_resume", "goal_cancel", "goal_resume"] {
            let result = tool
                .execute(json!({"action": action, "goal_id": goal.id}))
                .await
                .unwrap();
            assert!(result.success, "{action}: {:?}", result.error);
        }
        assert!(store::get_goal(&config, &goal.id).unwrap().enabled);
    }

    #[tokio::test]
    async fn trusted_owner_scope_cannot_read_or_mutate_another_owners_task() {
        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        std::fs::create_dir_all(&config.workspace_dir).unwrap();
        let security = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
        let tool = XinTool::new(new_shared(config.clone()), security);
        let owner_a = json!({
            "channel": "telegram",
            "sender": "user_a",
            "chat_id": "chat-a"
        });
        let owner_b = json!({
            "channel": "telegram",
            "sender": "user_b",
            "chat_id": "chat-b"
        });
        assert!(
            tool.execute(json!({
                "action": "add",
                "name": "private-task",
                "payload": "inspect",
                "_prx_scope_vouched": true,
                "_prx_scope": owner_a
            }))
            .await
            .unwrap()
            .success
        );
        let task = store::list_tasks(&config).unwrap().remove(0);

        let denied = tool
            .execute(json!({
                "action": "get",
                "task_id": task.id,
                "_prx_scope_vouched": true,
                "_prx_scope": owner_b
            }))
            .await
            .unwrap();
        assert!(!denied.success);
        assert!(denied.error.unwrap().contains("owner scope"));
    }

    /// R-CRON F-7: xin's owner rule compared owners only, so the terminal UI
    /// and the local-operator CLI tuple (two different owners) could not manage each other's
    /// tasks, nor any network-created task. The local-process operator now
    /// sees and manages every task and goal, as with cron; every other caller
    /// stays confined to its own owner, and the operator changing a task does
    /// not change its origin.
    ///
    /// MUTATION GUARD: drop the operator exemption and the operator rows go red.
    #[tokio::test]
    async fn the_local_operator_manages_every_xin_task() {
        use crate::cron::origin_test_support::{Surface, execute_as, surface_context};

        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        std::fs::create_dir_all(&config.workspace_dir).unwrap();
        let security = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
        let tool = || Box::new(XinTool::new(new_shared(config.clone()), Arc::clone(&security)));
        let created = execute_as(
            tool(),
            surface_context(&config, Surface::Webhook),
            json!({"action": "add", "name": "webhook-task", "payload": "inspect"}),
        )
        .await;
        assert!(created.success, "{created:?}");
        let task = store::list_tasks(&config).unwrap().remove(0);

        for surface in [Surface::Terminal, Surface::AgentCli] {
            let listed = execute_as(tool(), surface_context(&config, surface), json!({"action": "list"})).await;
            assert!(listed.output.contains(&task.id), "{surface:?}: {listed:?}");
            let paused = execute_as(
                tool(),
                surface_context(&config, surface),
                json!({"action": "update", "task_id": task.id, "priority": "high"}),
            )
            .await;
            assert!(
                paused.success,
                "{surface:?}: the operator manages every task: {paused:?}"
            );
        }
        assert_eq!(
            store::get_task(&config, &task.id).unwrap().origin,
            task.origin,
            "managing a task never changes its origin"
        );
    }

    #[tokio::test]
    async fn scoped_owner_runs_accepts_blank_optional_goal_and_step_ids_for_task_runs() {
        use std::time::Duration;

        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        std::fs::create_dir_all(&config.workspace_dir).unwrap();
        let security = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
        let tool = XinTool::new(new_shared(config.clone()), security);
        let owner_a = json!({
            "channel": "telegram",
            "sender": "user_a",
            "chat_id": "chat-a"
        });
        let owner_b = json!({
            "channel": "telegram",
            "sender": "user_b",
            "chat_id": "chat-b"
        });

        let added = tool
            .execute(json!({
                "action": "add",
                "name": "scoped-shell-task",
                "execution_mode": "shell",
                "payload": "echo r31-xin-run-output",
                "_prx_scope_vouched": true,
                "_prx_scope": owner_a
            }))
            .await
            .unwrap();
        assert!(added.success, "{:?}", added.error);
        let task = store::list_tasks(&config).unwrap().remove(0);

        let ran = tokio::time::timeout(
            Duration::from_secs(10),
            tool.execute(json!({
                "action": "run",
                "task_id": task.id,
                "_prx_scope_vouched": true,
                "_prx_scope": owner_a
            })),
        )
        .await
        .expect("test: xin manual run timeout")
        .unwrap();
        assert!(ran.success, "{:?}", ran.error);

        let got = tool
            .execute(json!({
                "action": "get",
                "task_id": task.id,
                "_prx_scope_vouched": true,
                "_prx_scope": owner_a
            }))
            .await
            .unwrap();
        assert!(got.success, "{:?}", got.error);
        assert!(got.output.contains("Runs:        1"), "{}", got.output);

        // Exact empty strings `""` and whitespace-only strings `"   "` on unused
        // sibling IDs must both succeed directly under the default Raw dialect.
        let runs_empty = tool
            .execute(json!({
                "action": "runs",
                "task_id": task.id,
                "goal_id": "",
                "step_id": "",
                "_prx_scope_vouched": true,
                "_prx_scope": owner_a
            }))
            .await
            .unwrap();
        assert!(runs_empty.success, "{:?}", runs_empty.error);
        assert!(
            runs_empty.output.contains("r31-xin-run-output"),
            "{}",
            runs_empty.output
        );

        let runs_blank = tool
            .execute(json!({
                "action": "runs",
                "task_id": task.id,
                "goal_id": "   ",
                "step_id": "   ",
                "_prx_scope_vouched": true,
                "_prx_scope": owner_a
            }))
            .await
            .unwrap();
        assert!(runs_blank.success, "{:?}", runs_blank.error);
        assert!(
            runs_blank.output.contains("r31-xin-run-output"),
            "{}",
            runs_blank.output
        );

        let denied = tool
            .execute(json!({
                "action": "runs",
                "task_id": task.id,
                "goal_id": "",
                "step_id": "",
                "_prx_scope_vouched": true,
                "_prx_scope": owner_b
            }))
            .await
            .unwrap();
        assert!(!denied.success);
        assert_eq!(
            denied.error.as_deref(),
            Some("Xin subject not found in the caller's owner scope")
        );

        // When all three IDs are empty strings `""`, `validate_execution_contract`
        // must reject the call with `ToolArgumentError` before `XinTool` runs.
        let all_empty_err = tool
            .execute(json!({
                "action": "runs",
                "task_id": "",
                "goal_id": "",
                "step_id": "",
                "_prx_scope_vouched": true,
                "_prx_scope": owner_a
            }))
            .await
            .expect_err("all-empty runs IDs must be rejected by execution contract");
        let typed = all_empty_err
            .downcast_ref::<crate::tools::schema::ToolArgumentError>()
            .expect("expected ToolArgumentError");
        assert_eq!(typed.tool, "xin");

        // Single-target actions still reject an empty target ID while accepting
        // empty unused sibling IDs under the default Raw dialect.
        let empty_get_err = tool
            .execute(json!({
                "action": "get",
                "task_id": ""
            }))
            .await
            .expect_err("empty required task_id on get must fail execution contract");
        let empty_get_typed = empty_get_err
            .downcast_ref::<crate::tools::schema::ToolArgumentError>()
            .expect("expected ToolArgumentError");
        assert!(
            empty_get_typed.issues.iter().any(|issue| issue.path == "$.task_id"),
            "{:?}",
            empty_get_typed.issues
        );

        let get_with_empty_siblings = tool
            .execute(json!({
                "action": "get",
                "task_id": task.id,
                "goal_id": "",
                "step_id": "",
                "_prx_scope_vouched": true,
                "_prx_scope": owner_a
            }))
            .await
            .unwrap();
        assert!(get_with_empty_siblings.success, "{:?}", get_with_empty_siblings.error);
    }

    #[tokio::test]
    async fn published_schema_omits_root_id_min_length_while_contract_rejects_empty_target_ids() {
        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        std::fs::create_dir_all(&config.workspace_dir).unwrap();
        let security = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
        let tool = XinTool::new(new_shared(config), security);

        let published = tool.parameters_schema();
        crate::tools::schema::SchemaCleanr::validate(&published).expect("published xin schema must validate");
        crate::tools::schema::SchemaCleanr::validate(tool.execution_schema())
            .expect("execution xin schema must validate");

        for field in ["task_id", "goal_id", "step_id"] {
            let prop = published
                .pointer(&format!("/properties/{field}"))
                .expect("published ID property exists");
            assert!(
                prop.get("minLength").is_none(),
                "published {field} must not declare root minLength: {prop}"
            );
        }

        for invalid in [
            json!({"action": "get", "task_id": ""}),
            json!({"action": "get", "task_id": "", "goal_id": "g-1", "step_id": "s-1"}),
            json!({"action": "update", "task_id": "", "priority": "high"}),
            json!({"action": "goal_get", "goal_id": ""}),
            json!({"action": "step_add", "goal_id": "", "name": "step", "payload": "echo ok"}),
            json!({"action": "step_get", "step_id": ""}),
            json!({"action": "runs", "task_id": "", "goal_id": "", "step_id": ""}),
        ] {
            let err = tool
                .execute(invalid.clone())
                .await
                .expect_err("empty required target ID must fail execution contract");
            assert!(
                err.downcast_ref::<crate::tools::schema::ToolArgumentError>().is_some(),
                "expected ToolArgumentError for {invalid}: {err}"
            );
        }
    }

    #[tokio::test]
    async fn scoped_owner_runs_with_blank_task_id_routes_to_goal_step_runs_and_enforces_owner_scope() {
        let tmp = TempDir::new().unwrap();
        let config = test_config(&tmp);
        std::fs::create_dir_all(&config.workspace_dir).unwrap();
        let security = Arc::new(SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir));
        let tool = XinTool::new(new_shared(config.clone()), security);
        let owner_a = json!({
            "channel": "telegram",
            "sender": "user_a",
            "chat_id": "chat-a"
        });
        let owner_b = json!({
            "channel": "telegram",
            "sender": "user_b",
            "chat_id": "chat-b"
        });

        let created_goal = tool
            .execute(json!({
                "action": "goal_add",
                "name": "scoped-goal",
                "steps": [{"name": "step-one", "execution_mode": "shell", "payload": "echo step-one"}],
                "_prx_scope_vouched": true,
                "_prx_scope": owner_a
            }))
            .await
            .unwrap();
        assert!(created_goal.success, "{:?}", created_goal.error);
        let goal = store::list_goals(&config).unwrap().remove(0);

        let owner_runs = tool
            .execute(json!({
                "action": "runs",
                "task_id": "",
                "goal_id": goal.id,
                "step_id": "",
                "_prx_scope_vouched": true,
                "_prx_scope": owner_a
            }))
            .await
            .unwrap();
        assert!(owner_runs.success, "{:?}", owner_runs.error);
        let parsed: serde_json::Value = serde_json::from_str(&owner_runs.output).expect("test: step runs JSON");
        assert!(
            parsed.get("runs").is_some_and(serde_json::Value::is_array),
            "expected step-runs JSON array: {parsed}"
        );

        let owner_runs_blank = tool
            .execute(json!({
                "action": "runs",
                "task_id": "   ",
                "goal_id": goal.id,
                "step_id": "   ",
                "_prx_scope_vouched": true,
                "_prx_scope": owner_a
            }))
            .await
            .unwrap();
        assert!(owner_runs_blank.success, "{:?}", owner_runs_blank.error);

        let denied_foreign = tool
            .execute(json!({
                "action": "runs",
                "task_id": "",
                "goal_id": goal.id,
                "step_id": "",
                "_prx_scope_vouched": true,
                "_prx_scope": owner_b
            }))
            .await
            .unwrap();
        assert!(!denied_foreign.success);
        assert_eq!(
            denied_foreign.error.as_deref(),
            Some("Xin subject not found in the caller's owner scope")
        );
    }
}
