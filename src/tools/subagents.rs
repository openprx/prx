//! subagents — manage spawned sub-agent runs.
//!
//! Aligns with OpenClaw's `subagents` interface:
//! - list: list active/recent sub-agent runs
//! - kill: terminate a running sub-agent
//! - steer: send a message to a running sub-agent

use super::sessions_read_model::RunOwnerScope;
use super::sessions_spawn::{
    KILLED_BY_USER_REASON, ProcessFinalization, ProcessTerminationRequestResult, SubAgentRun, SubAgentStatus,
    TaskFinalization, kill_finished_run,
};
use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::memory::{Memory, MemoryEventRecording, MemoryFabric, MessageEventScope};
use crate::security::policy::{ApprovalGrant, ResourceRiskLevel};
use crate::security::{SecurityPolicy, SideEffectGate};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::RwLock;

const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;

/// Manage running/recent sub-agent sessions created by `sessions_spawn`.
pub struct SubagentsTool {
    active_runs: Arc<RwLock<Vec<SubAgentRun>>>,
    security: Arc<SecurityPolicy>,
    memory: Option<Arc<dyn Memory>>,
    source_fabric: Option<MemoryFabric>,
    event_recording: MemoryEventRecording,
}

impl SubagentsTool {
    pub fn new(active_runs: Arc<RwLock<Vec<SubAgentRun>>>) -> Self {
        Self::with_security(active_runs, Arc::new(SecurityPolicy::default()))
    }

    pub fn with_security(active_runs: Arc<RwLock<Vec<SubAgentRun>>>, security: Arc<SecurityPolicy>) -> Self {
        Self {
            active_runs,
            security,
            memory: None,
            source_fabric: None,
            event_recording: MemoryEventRecording::default(),
        }
    }

    /// Logical lifecycle storage is independent of execution-memory isolation.
    pub(crate) fn with_source_fabric(mut self, fabric: MemoryFabric) -> Self {
        self.source_fabric = Some(fabric);
        self
    }

    pub fn with_shared_memory(mut self, memory: Arc<dyn Memory>) -> Self {
        self.memory = Some(memory);
        self
    }

    pub const fn with_event_recording(mut self, event_recording: MemoryEventRecording) -> Self {
        self.event_recording = event_recording;
        self
    }

    fn memory_fabric(&self) -> Option<MemoryFabric> {
        let memory_view = crate::memory::active_view::select_optional(&self.memory);
        self.source_fabric.clone().or_else(|| {
            memory_view.as_ref().map(|memory| {
                MemoryFabric::new(memory.clone(), self.security.effective_workspace_id())
                    .with_event_recording(self.event_recording)
            })
        })
    }

    async fn record_run_task_event(&self, run: &SubAgentRun, event_type: &str, detail: serde_json::Value) {
        let Some(fabric) = self.memory_fabric() else {
            return;
        };
        let mut scope = MessageEventScope::new("subagents", crate::memory::MemoryVisibility::Workspace)
            .with_session_key(run.session_scope_key.clone())
            .with_run_id(run.id.clone());
        if let Some(owner_id) = run.owner_id.as_deref() {
            scope = scope.with_owner_id(owner_id);
        }
        if let Some(parent_run_id) = run.parent_run_id.as_deref() {
            scope = scope.with_parent_run_id(parent_run_id);
        }
        // MA-01b5: a control event on a stamped run lands in the run's partition.
        scope.agent_partition = run.agent_partition.clone();
        let payload = json!({
            "task": run.task,
            "status": status_label(&run.status),
            "owner_id": run.owner_id,
            "topic_id": run.topic_id,
            "parent_task_id": run.parent_run_id,
            "source_message_event_id": run.source_message_event_id,
            "detail": detail
        });
        if let Err(error) = fabric
            .record_task_event(scope, run.id.clone(), event_type.to_string(), Some(payload.to_string()))
            .await
        {
            tracing::warn!(run_id = %run.id, event_type, "failed to record subagents task event: {error}");
        }
    }

    async fn execute_list(
        &self,
        status_filter: &str,
        limit: usize,
        owner_scope: &RunOwnerScope,
    ) -> anyhow::Result<ToolResult> {
        let runs = self.active_runs.read().await;
        let filtered: Vec<&SubAgentRun> = runs
            .iter()
            .filter(|r| owner_scope.admits(r.owner_id.as_deref(), r.agent_partition.as_ref()))
            .filter(|r| match status_filter {
                "running" => matches!(r.status, SubAgentStatus::Running),
                "completed" => matches!(r.status, SubAgentStatus::Completed(_)),
                "failed" => matches!(r.status, SubAgentStatus::Failed(_) | SubAgentStatus::Cancelled(_)),
                "cancelled" => matches!(r.status, SubAgentStatus::Cancelled(_)),
                _ => true,
            })
            .take(limit)
            .collect();

        if filtered.is_empty() {
            return Ok(ToolResult {
                success: true,
                output: format!("No subagents found (filter: {status_filter})."),
                error: None,
            });
        }

        let lines: Vec<String> = filtered
            .iter()
            .map(|r| {
                let status = match &r.status {
                    SubAgentStatus::Running => "running".to_string(),
                    SubAgentStatus::AwaitingInput { prompt } => {
                        format!("awaiting approval: {prompt}")
                    }
                    SubAgentStatus::Completed(msg) => {
                        let preview = msg.chars().take(60).collect::<String>();
                        let ellipsis = if msg.len() > 60 { "…" } else { "" };
                        format!("completed: {preview}{ellipsis}")
                    }
                    SubAgentStatus::Failed(e) => format!("failed: {e}"),
                    SubAgentStatus::Cancelled(e) => format!("cancelled: {e}"),
                };
                let age = (Utc::now() - r.started_at).num_seconds();
                format!("• `{}` [{age}s ago] {status}\n  task: {}", r.id, r.task)
            })
            .collect();

        Ok(ToolResult {
            success: true,
            output: format!(
                "Subagents ({} shown, filter: {}):\n\n{}",
                filtered.len(),
                status_filter,
                lines.join("\n\n")
            ),
            error: None,
        })
    }

    async fn execute_kill(
        &self,
        run_id: &str,
        approval_grant: Option<&ApprovalGrant>,
        owner_scope: &RunOwnerScope,
    ) -> anyhow::Result<ToolResult> {
        let mut runs = self.active_runs.write().await;
        let Some(run) = runs
            .iter_mut()
            .find(|r| r.id == run_id && owner_scope.admits(r.owner_id.as_deref(), r.agent_partition.as_ref()))
        else {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("No subagent found with ID `{run_id}`.")),
            });
        };

        match &run.status {
            SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. } => {
                let operation_name = format!("subagents:kill:{run_id}");
                if let Err(error) = SideEffectGate::new(&crate::tools::effective_autonomy::call_policy(&self.security))
                    .authorize_resource_operation(
                        self.name(),
                        &operation_name,
                        ResourceRiskLevel::Medium,
                        approval_grant,
                    )
                {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(error),
                    });
                }
                if let Some(control) = run.process_control.clone() {
                    drop(runs);
                    // The shared constant, not a wording of this tool's own:
                    // the reason string is the *only* carrier of "an operator
                    // ended this" through to `join`'s classification, and this
                    // tool writes into the same `active_runs` that `join`
                    // reads. Any private phrasing here lands the member in
                    // `failed`, telling the model its sub-task gave up when in
                    // fact somebody killed it.
                    //
                    // MUTATION GUARD: put a literal back here and
                    // `a_kill_from_this_tool_is_joined_as_killed_not_failed`
                    // fails.
                    return match control.request_termination(KILLED_BY_USER_REASON).await {
                        ProcessTerminationRequestResult::Finalized(ProcessFinalization::Terminated) => Ok(ToolResult {
                            success: true,
                            output: format!("Subagent `{run_id}` terminated."),
                            error: None,
                        }),
                        ProcessTerminationRequestResult::Finalized(ProcessFinalization::Natural) => Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!(
                                "Subagent `{run_id}` finalized before the termination request won."
                            )),
                        }),
                        ProcessTerminationRequestResult::Finalized(ProcessFinalization::TerminationFailed) => {
                            Ok(ToolResult {
                                success: false,
                                output: String::new(),
                                error: Some(format!(
                                    "Subagent `{run_id}` could not be terminated by its process owner."
                                )),
                            })
                        }
                        ProcessTerminationRequestResult::Finalized(ProcessFinalization::Unconfirmed) => {
                            Ok(ToolResult {
                                success: false,
                                output: String::new(),
                                error: Some(format!(
                                    "Subagent `{run_id}` cleanup and settlement remain unconfirmed."
                                )),
                            })
                        }
                        ProcessTerminationRequestResult::Pending => Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!(
                                "Termination was requested for subagent `{run_id}`, but its process owner is still pending reap; the run remains active."
                            )),
                        }),
                    };
                }
                let control = run.task_control.clone();
                drop(runs);
                let Some(control) = control else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Task termination owner is unavailable; completion is unconfirmed".to_owned()),
                    });
                };
                match control.request_termination(KILLED_BY_USER_REASON).await {
                    Some(TaskFinalization::Terminated) => {}
                    Some(TaskFinalization::Natural) => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!(
                                "Subagent `{run_id}` finalized before termination was confirmed."
                            )),
                        });
                    }
                    Some(TaskFinalization::Unconfirmed) | None => {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!("Termination for subagent `{run_id}` remains unconfirmed.")),
                        });
                    }
                }
                let event_run = self
                    .active_runs
                    .read()
                    .await
                    .iter()
                    .find(|run| run.id == run_id)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("terminated task row is unavailable"))?;
                self.record_run_task_event(&event_run, "task.killed", json!({ "operation": "subagents.kill" }))
                    .await;

                Ok(ToolResult {
                    success: true,
                    output: format!("Subagent `{run_id}` terminated."),
                    error: None,
                })
            }
            // A finished run may have left background jobs running
            // (`nohup ... &`): the kill ends those it recorded.
            SubAgentStatus::Completed(_) => {
                let control = run.process_control.clone();
                drop(runs);
                let fallback = ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!(
                        "Subagent `{run_id}` had already finished; nothing was running."
                    )),
                };
                Ok(kill_finished_run(control, &format!("Subagent `{run_id}`"), fallback).await)
            }
            SubAgentStatus::Failed(e) | SubAgentStatus::Cancelled(e) => {
                let was_terminated = run
                    .process_control
                    .as_ref()
                    .is_some_and(|control| control.finalization() == Some(ProcessFinalization::Terminated))
                    || run
                        .task_control
                        .as_ref()
                        .is_some_and(|control| control.finalization() == Some(TaskFinalization::Terminated));
                let fallback = ToolResult {
                    success: was_terminated,
                    output: if was_terminated {
                        format!("Subagent `{run_id}` terminated.")
                    } else {
                        String::new()
                    },
                    error: (!was_terminated).then(|| {
                        format!(
                            "Subagent `{run_id}` already {}: {e}; nothing was running.",
                            status_label(&run.status)
                        )
                    }),
                };
                let control = run.process_control.clone();
                drop(runs);
                Ok(kill_finished_run(control, &format!("Subagent `{run_id}`"), fallback).await)
            }
        }
    }

    async fn execute_steer(
        &self,
        run_id: &str,
        message: &str,
        approval_grant: Option<&ApprovalGrant>,
        owner_scope: &RunOwnerScope,
    ) -> anyhow::Result<ToolResult> {
        // The sender is cloned out and the registry guard dropped before the
        // send: the steer channel is bounded, so a send can park until the
        // sub-agent drains it, and parking while holding this guard would
        // deadlock against the receiving loop's own registry writes.
        let (steer_tx, steered_run) = {
            let runs = self.active_runs.read().await;
            let Some(run) = runs
                .iter()
                .find(|r| r.id == run_id && owner_scope.admits(r.owner_id.as_deref(), r.agent_partition.as_ref()))
            else {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!("No subagent found with ID `{run_id}`.")),
                });
            };

            match &run.status {
                SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. } => {
                    if let Some(ref tx) = run.steer_tx {
                        let operation_name = format!("subagents:steer:{run_id}");
                        if let Err(error) =
                            SideEffectGate::new(&crate::tools::effective_autonomy::call_policy(&self.security))
                                .authorize_resource_operation(
                                    self.name(),
                                    &operation_name,
                                    ResourceRiskLevel::Low,
                                    approval_grant,
                                )
                        {
                            return Ok(ToolResult {
                                success: false,
                                output: String::new(),
                                error: Some(error),
                            });
                        }
                        (tx.clone(), run.clone())
                    } else {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!("Subagent `{run_id}` is running but cannot be steered.")),
                        });
                    }
                }
                SubAgentStatus::Completed(_) => {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!("Subagent `{run_id}` already completed; cannot steer.")),
                    });
                }
                SubAgentStatus::Failed(e) | SubAgentStatus::Cancelled(e) => {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!(
                            "Subagent `{run_id}` already {} ({e}); cannot steer.",
                            status_label(&run.status)
                        )),
                    });
                }
            }
        };

        // Backpressure, not loss: a full queue slows this caller down instead of
        // growing without bound. `send` only fails once the receiver is gone.
        steer_tx
            .send(message.to_string())
            .await
            .map_err(|_| anyhow::anyhow!("Subagent message channel closed"))?;

        self.record_run_task_event(
            &steered_run,
            "task.steered",
            json!({
                "operation": "subagents.steer",
                "message_preview": message.chars().take(500).collect::<String>()
            }),
        )
        .await;
        Ok(ToolResult {
            success: true,
            output: format!("Message sent to subagent `{run_id}`."),
            error: None,
        })
    }
}

const fn status_label(status: &SubAgentStatus) -> &'static str {
    match status {
        SubAgentStatus::Running => "running",
        SubAgentStatus::AwaitingInput { .. } => "awaiting-input",
        SubAgentStatus::Completed(_) => "completed",
        SubAgentStatus::Failed(_) => "failed",
        SubAgentStatus::Cancelled(_) => "cancelled",
    }
}

impl SubagentsTool {
    fn execution_schema(&self) -> &'static std::sync::Arc<serde_json::Value> {
        static SCHEMA: std::sync::LazyLock<std::sync::Arc<serde_json::Value>> = std::sync::LazyLock::new(|| {
            std::sync::Arc::new({
                crate::tools::schema::with_default_action_requirements(
                    json!({
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["list", "kill", "steer"],
                                "default": "list",
                                "description": "Action to perform: 'list' shows active and recent runs, 'kill' terminates a run, 'steer' sends a message into a running one."
                            },
                            "run_id": {
                                "type": "string",
                                "description": "Target run ID; required for 'kill' and 'steer'."
                            },
                            "message": {
                                "type": "string",
                                "minLength": 1,
                                "description": "Message to send into the run; required for 'steer'."
                            },
                            "status": {
                                "type": "string",
                                "enum": ["all", "running", "completed", "failed", "cancelled"],
                                "default": "all",
                                "description": "Optional status filter for 'list'. 'failed' also lists cancelled runs; 'cancelled' lists only runs stopped on request."
                            },
                            "limit": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 100,
                                "description": "Maximum number of results for 'list' (default 20)."
                            }
                        },
                        "required": []
                    }),
                    "action",
                    "list",
                    &[
                        crate::tools::schema::ActionRequirement {
                            action: "kill",
                            required: &["run_id"],
                        },
                        crate::tools::schema::ActionRequirement {
                            action: "steer",
                            required: &["run_id", "message"],
                        },
                    ],
                )
            })
        });
        &SCHEMA
    }
}

#[async_trait]
impl Tool for SubagentsTool {
    fn name(&self) -> &str {
        "subagents"
    }

    fn description(&self) -> &str {
        "Manage sub-agents spawned by sessions_spawn: 'list' shows active and recent runs, 'kill' terminates a run, and 'steer' sends a message into a running one."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        crate::tools::schema::publish_flat_schema(self.execution_schema())
    }

    fn execution_parameters_schema(&self) -> Option<std::sync::Arc<serde_json::Value>> {
        Some(std::sync::Arc::clone(self.execution_schema()))
    }

    async fn execute(&self, mut args: serde_json::Value) -> anyhow::Result<ToolResult> {
        crate::tools::schema::validate_execution_contract(self.name(), self.execution_schema(), &mut args)?;
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
        let approval_grant = ApprovalGrant::from_runtime_args(self.name(), &args);
        // OWNER-VIS: list, kill and steer reach only the runs this caller's
        // owner started; the local-process operator reaches them all. A run
        // outside the scope answers exactly like a missing one.
        let owner_scope = RunOwnerScope::from_args(&args);
        match action {
            "list" => {
                let status = args.get("status").and_then(|v| v.as_str()).unwrap_or("all");
                let limit = super::limits::bounded_limit(&args, "limit", DEFAULT_LIMIT, MAX_LIMIT);
                self.execute_list(status, limit, &owner_scope).await
            }
            "kill" => {
                let run_id = args
                    .get("run_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("Missing 'run_id' parameter for kill action"))?;
                self.execute_kill(run_id, approval_grant.as_ref(), &owner_scope).await
            }
            "steer" => {
                let run_id = args
                    .get("run_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("Missing 'run_id' parameter for steer action"))?;
                let message = args
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("Missing 'message' parameter for steer action"))?;
                self.execute_steer(run_id, message, approval_grant.as_ref(), &owner_scope)
                    .await
            }
            _ => Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!(
                    "Unsupported action '{action}'. Valid actions: list, kill, steer."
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

#[allow(clippy::indexing_slicing)]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::traits::{Channel, ChannelMessage, SendMessage};
    use crate::memory::{MemoryPrincipal, SqliteMemory};
    use crate::tools::sessions_spawn::{ProcessRunControl, SessionsSpawnTool, attach_test_task_mode_owner};
    use chrono::Utc;

    /// The shared action contract every action-dispatched tool is held to:
    /// the tool-list description and the `action` parameter's own description
    /// must each name every enumerated action, and no parameter may ship
    /// undescribed.
    #[tokio::test]
    async fn subagents_action_tool_contract() {
        let tool = SubagentsTool::new(Arc::new(RwLock::new(Vec::new())));
        crate::tools::schema::assert_flat_execution_contract(&tool, tool.execution_schema()).await;
        crate::tools::schema::action_contract::assert_action_tool_contract(
            tool.name(),
            tool.description(),
            tool.execution_schema(),
        );
    }

    fn make_run(id: &str, status: SubAgentStatus) -> SubAgentRun {
        SubAgentRun {
            agent_partition: None,
            progress: crate::agent::idle::child_beat(),
            batch_id: None,
            id: id.to_string(),
            task: "test-task".to_string(),
            owner_id: None,
            topic_id: None,
            source_message_event_id: None,
            started_at: Utc::now(),
            finished_at: None,
            status,
            recipient: None,
            channel_name: None,
            abort_handle: None,
            process_control: None,
            task_control: None,
            history: Arc::new(RwLock::new(Vec::new())),
            steer_tx: None,
            parent_run_id: None,
            parent_session_key: None,
            recovered_from_restart: false,
            session_scope_key: "test-session".to_string(),
            spawn_depth: 0,
            delegation: None,
            token_usage_records: Vec::new(),
        }
    }

    /// A channel that swallows everything: this tool never sends on it, and the
    /// `sessions_spawn` tool built below is only ever asked to `join`.
    struct SilentChannel;

    #[async_trait::async_trait]
    impl Channel for SilentChannel {
        fn name(&self) -> &str {
            "silent"
        }

        async fn send(&self, _message: &SendMessage) -> anyhow::Result<()> {
            Ok(())
        }

        async fn listen(&self, _tx: tokio::sync::mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
            Ok(())
        }
    }

    /// A provider that is never called: `join` reads `active_runs` and nothing
    /// else, so no turn is ever driven in these tests.
    struct UnusedProvider;

    #[async_trait::async_trait]
    impl crate::providers::Provider for UnusedProvider {
        async fn chat_with_system(
            &self,
            _system: Option<&str>,
            _message: &str,
            _model: &str,
            _temperature: f64,
        ) -> anyhow::Result<String> {
            Ok(String::new())
        }
    }

    /// A `sessions_spawn` tool sharing one `active_runs` registry, so a kill
    /// written by `SubagentsTool` is read back by the real `join` classifier
    /// rather than by a re-implementation of it in the test.
    fn join_capable_spawn_tool() -> SessionsSpawnTool {
        SessionsSpawnTool::new(
            Arc::new(SilentChannel),
            "test-provider",
            "test-model",
            0.7,
            Arc::new(crate::security::SecurityPolicy::default()),
            std::path::PathBuf::from("/tmp"),
            crate::config::MultimodalConfig::default(),
            std::collections::HashMap::new(),
            None,
            crate::providers::ProviderRuntimeOptions::default(),
            crate::config::SessionsSpawnConfig::default(),
        )
        .with_test_parent_provider(Arc::new(UnusedProvider))
    }

    fn kill_grant(run_id: &str) -> serde_json::Value {
        serde_json::to_value(ApprovalGrant::for_resource_operation(
            "subagents",
            &format!("subagents:kill:{run_id}"),
            "test",
            None,
        ))
        .expect("test: a grant serializes")
    }

    /// A run this tool kills must land in `join`'s **killed** bucket, never in
    /// **failed**.
    ///
    /// `SubagentsTool` and `SessionsSpawnTool` share one `active_runs`, and the
    /// only thing that crosses that hand-off is the reason string. The two
    /// buckets mean opposite things to the model that spawned the batch:
    /// `failed` says the sub-task concluded the work could not be done, while
    /// `killed` says a person ended a run that was otherwise fine. Retrying is
    /// right for exactly one of them.
    ///
    /// MUTATION GUARD: write a literal of this tool's own at either kill site
    /// instead of `KILLED_BY_USER_REASON` and the member below moves to
    /// `failed`.
    #[tokio::test]
    async fn a_kill_from_this_tool_is_joined_as_killed_not_failed() {
        let spawn_tool = join_capable_spawn_tool();
        let runs = spawn_tool.active_runs_arc();
        {
            let mut guard = runs.write().await;
            let mut run = make_run("batch-victim", SubAgentStatus::Running);
            run.batch_id = Some("batch-1".to_string());
            guard.push(run);
        }
        attach_test_task_mode_owner(Arc::clone(&runs), "batch-victim")
            .await
            .expect("test: running batch member has a task owner");

        let subagents = SubagentsTool::new(runs.clone());
        let killed = subagents
            .execute(json!({
                "action": "kill",
                "run_id": "batch-victim",
                crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG: kill_grant("batch-victim"),
            }))
            .await
            .expect("test: the kill tool call must not error");
        assert!(killed.success, "{killed:?}");

        let joined = spawn_tool
            .execute(json!({"action": "join", "batch_id": "batch-1"}))
            .await
            .expect("test: the join tool call must not error");
        assert!(joined.success, "{joined:?}");
        let summary: serde_json::Value =
            serde_json::from_str(&joined.output).expect("test: join returns a json summary");
        assert_eq!(
            summary["killed"].as_array().map(Vec::len),
            Some(1),
            "a member ended through subagents.kill must be reported as killed: {summary}"
        );
        assert!(
            summary["failed"].as_array().is_some_and(Vec::is_empty),
            "a killed member must never be reported as a task that failed on its own terms: {summary}"
        );
    }

    #[test]
    fn name_is_subagents() {
        let tool = SubagentsTool::new(Arc::new(RwLock::new(Vec::new())));
        assert_eq!(tool.name(), "subagents");
    }

    #[tokio::test]
    async fn list_empty_succeeds() {
        let tool = SubagentsTool::new(Arc::new(RwLock::new(Vec::new())));
        let result = tool.execute(json!({"action":"list"})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("No subagents"));
    }

    #[tokio::test]
    async fn kill_running_marks_cancelled() {
        let run = make_run("run-1", SubAgentStatus::Running);
        let runs = Arc::new(RwLock::new(vec![run]));
        attach_test_task_mode_owner(Arc::clone(&runs), "run-1")
            .await
            .expect("test: running sub-agent has a task owner");
        let tool = SubagentsTool::with_security(
            runs.clone(),
            Arc::new(crate::security::SecurityPolicy {
                autonomy: crate::security::AutonomyLevel::Supervised,
                ..crate::security::SecurityPolicy::default()
            }),
        );

        let result = tool
            .execute(json!({
                "action":"kill",
                "run_id":"run-1",
                crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG:
                    serde_json::to_value(ApprovalGrant::for_resource_operation(
                        "subagents",
                        "subagents:kill:run-1",
                        "test",
                        None
                    )).unwrap()
            }))
            .await
            .unwrap();
        assert!(result.success);

        let guard = runs.read().await;
        let run = guard.iter().find(|r| r.id == "run-1").unwrap();
        // A killed live run is cancelled, not failed (e61aaa7e1).
        assert!(
            matches!(run.status, SubAgentStatus::Cancelled(_)),
            "a kill must mark the running run cancelled: {:?}",
            run.status
        );
    }

    #[tokio::test]
    async fn process_kill_waits_for_owner_and_is_idempotent() {
        let control = ProcessRunControl::new_for_test();
        let mut run = make_run("process-run", SubAgentStatus::Running);
        run.process_control = Some(control.clone());
        let runs = Arc::new(RwLock::new(vec![run]));
        let tool = SubagentsTool::new(runs.clone());
        let owner = {
            let control = control.clone();
            let runs = runs.clone();
            tokio::spawn(async move {
                let reason = control.wait_for_termination_for_test().await;
                assert_eq!(reason, KILLED_BY_USER_REASON);
                runs.write().await[0].status = SubAgentStatus::Failed(reason);
                control.finalize_for_test(ProcessFinalization::Terminated);
            })
        };
        let args = || {
            json!({
                "action":"kill",
                "run_id":"process-run",
                crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG:
                    serde_json::to_value(ApprovalGrant::for_resource_operation(
                        "subagents",
                        "subagents:kill:process-run",
                        "test",
                        None
                    )).unwrap()
            })
        };

        let first = tool.execute(args()).await.unwrap();
        assert!(first.success);
        owner.await.unwrap();
        let repeated = tool.execute(args()).await.unwrap();
        assert!(repeated.success);
        assert_eq!(control.finalization(), Some(ProcessFinalization::Terminated));
    }

    #[tokio::test]
    async fn process_kill_reports_pending_without_claiming_owner_failure() {
        let control = ProcessRunControl::new_pending_for_test();
        let mut run = make_run("pending-process", SubAgentStatus::Running);
        run.process_control = Some(control.clone());
        let runs = Arc::new(RwLock::new(vec![run]));
        let tool = SubagentsTool::new(runs.clone());

        let result = tool
            .execute(json!({
                "action":"kill",
                "run_id":"pending-process",
                crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG:
                    serde_json::to_value(ApprovalGrant::for_resource_operation(
                        "subagents",
                        "subagents:kill:pending-process",
                        "test",
                        None
                    )).unwrap()
            }))
            .await
            .unwrap();

        assert!(!result.success);
        let error = result.error.unwrap();
        assert!(error.contains("still pending reap"));
        assert!(!error.contains("could not be terminated"));
        assert_eq!(control.finalization(), None);
        assert!(matches!(runs.read().await[0].status, SubAgentStatus::Running));
    }

    #[tokio::test]
    async fn kill_running_records_task_event() {
        let tmp = tempfile::TempDir::new().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let mut run = make_run("run-kill-ledger", SubAgentStatus::Running);
        run.owner_id = Some("owner-a".to_string());
        run.topic_id = Some("topic-a".to_string());
        run.source_message_event_id = Some("msg-a".to_string());
        run.parent_run_id = Some("parent-a".to_string());
        let runs = Arc::new(RwLock::new(vec![run]));
        attach_test_task_mode_owner(Arc::clone(&runs), "run-kill-ledger")
            .await
            .expect("test: recorded sub-agent has a task owner");
        let tool = SubagentsTool::with_security(
            runs.clone(),
            Arc::new(crate::security::SecurityPolicy {
                workspace_dir: tmp.path().to_path_buf(),
                ..crate::security::SecurityPolicy::default()
            }),
        )
        .with_shared_memory(memory.clone());

        let result = tool
            .execute(json!({
                "action":"kill",
                "run_id":"run-kill-ledger",
                crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG:
                    serde_json::to_value(ApprovalGrant::for_resource_operation(
                        "subagents",
                        "subagents:kill:run-kill-ledger",
                        "test",
                        None
                    )).unwrap()
            }))
            .await
            .unwrap();
        assert!(result.success);

        let events = memory
            .list_memory_events_since(
                &MemoryPrincipal {
                    require_owner_match: false,
                    workspace_id: tmp.path().to_string_lossy().to_string(),
                    agent_id: None,
                    persona_id: None,
                    session_key: Some("test-session".to_string()),
                    channel: None,
                    sender: None,
                    owner_id: None,
                    legacy_session_key: None,
                    agent_partition: None,
                },
                0,
                10,
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "task.killed");
        assert_eq!(events[0].subject_table, "tasks");
        assert_eq!(events[0].subject_id, "run-kill-ledger");
        let payload = events[0].payload_json.as_deref().unwrap_or_default();
        assert!(payload.contains("\"operation\":\"subagents.kill\""));
        assert!(payload.contains("\"source_message_event_id\":\"msg-a\""));
    }

    #[tokio::test]
    async fn kill_running_requires_resource_grant() {
        let run = make_run("run-1", SubAgentStatus::Running);
        let runs = Arc::new(RwLock::new(vec![run]));
        let tool = SubagentsTool::with_security(
            runs.clone(),
            Arc::new(crate::security::SecurityPolicy {
                autonomy: crate::security::AutonomyLevel::Supervised,
                ..crate::security::SecurityPolicy::default()
            }),
        );

        let result = tool.execute(json!({"action":"kill","run_id":"run-1"})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap_or_default().contains("runtime approval grant"));

        let guard = runs.read().await;
        let run = guard.iter().find(|r| r.id == "run-1").unwrap();
        assert!(matches!(run.status, SubAgentStatus::Running));
    }

    #[tokio::test]
    async fn steer_running_sends_message() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(crate::tools::sessions_spawn::STEER_CHANNEL_CAPACITY);
        let run = SubAgentRun {
            agent_partition: None,
            progress: crate::agent::idle::child_beat(),
            batch_id: None,
            id: "run-2".into(),
            task: "task".into(),
            owner_id: None,
            topic_id: None,
            source_message_event_id: None,
            started_at: Utc::now(),
            finished_at: None,
            status: SubAgentStatus::Running,
            recipient: None,
            channel_name: None,
            abort_handle: None,
            process_control: None,
            task_control: None,
            history: Arc::new(RwLock::new(Vec::new())),
            steer_tx: Some(tx),
            parent_run_id: None,
            parent_session_key: None,
            recovered_from_restart: false,
            session_scope_key: "test-session".to_string(),
            spawn_depth: 0,
            delegation: None,
            token_usage_records: Vec::new(),
        };
        let tool = SubagentsTool::new(Arc::new(RwLock::new(vec![run])));

        let result = tool
            .execute(json!({"action":"steer","run_id":"run-2","message":"pivot"}))
            .await
            .unwrap();
        assert!(result.success);
        assert_eq!(rx.try_recv().unwrap(), "pivot");
    }

    #[tokio::test]
    async fn steer_running_records_task_event() {
        let tmp = tempfile::TempDir::new().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(crate::tools::sessions_spawn::STEER_CHANNEL_CAPACITY);
        let run = SubAgentRun {
            agent_partition: None,
            progress: crate::agent::idle::child_beat(),
            batch_id: None,
            id: "run-steer-ledger".into(),
            task: "task".into(),
            owner_id: Some("owner-b".to_string()),
            topic_id: Some("topic-b".to_string()),
            source_message_event_id: Some("msg-b".to_string()),
            started_at: Utc::now(),
            finished_at: None,
            status: SubAgentStatus::Running,
            recipient: None,
            channel_name: None,
            abort_handle: None,
            process_control: None,
            task_control: None,
            history: Arc::new(RwLock::new(Vec::new())),
            steer_tx: Some(tx),
            parent_run_id: Some("parent-b".to_string()),
            parent_session_key: None,
            recovered_from_restart: false,
            session_scope_key: "test-session".to_string(),
            spawn_depth: 0,
            delegation: None,
            token_usage_records: Vec::new(),
        };
        let tool = SubagentsTool::with_security(
            Arc::new(RwLock::new(vec![run])),
            Arc::new(crate::security::SecurityPolicy {
                workspace_dir: tmp.path().to_path_buf(),
                ..crate::security::SecurityPolicy::default()
            }),
        )
        .with_shared_memory(memory.clone());

        let result = tool
            .execute(json!({"action":"steer","run_id":"run-steer-ledger","message":"pivot with ledger"}))
            .await
            .unwrap();
        assert!(result.success);
        assert_eq!(rx.try_recv().unwrap(), "pivot with ledger");

        let events = memory
            .list_memory_events_since(
                &MemoryPrincipal {
                    require_owner_match: false,
                    workspace_id: tmp.path().to_string_lossy().to_string(),
                    agent_id: None,
                    persona_id: None,
                    session_key: Some("test-session".to_string()),
                    channel: None,
                    sender: None,
                    owner_id: None,
                    legacy_session_key: None,
                    agent_partition: None,
                },
                0,
                10,
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, "task.steered");
        assert_eq!(events[0].subject_table, "tasks");
        assert_eq!(events[0].subject_id, "run-steer-ledger");
        let payload = events[0].payload_json.as_deref().unwrap_or_default();
        assert!(payload.contains("\"operation\":\"subagents.steer\""));
        assert!(payload.contains("\"source_message_event_id\":\"msg-b\""));
    }

    // ── Metadata ────────────────────────────────────────────────

    #[test]
    fn description_non_empty() {
        let tool = SubagentsTool::new(Arc::new(RwLock::new(Vec::new())));
        assert!(!tool.description().is_empty(), "expected a non-empty value");
    }

    #[test]
    fn schema_has_action_enum() {
        let tool = SubagentsTool::new(Arc::new(RwLock::new(Vec::new())));
        let schema = tool.execution_schema();
        let actions = schema["properties"]["action"]["enum"]
            .as_array()
            .expect("test: action enum");
        assert_eq!(actions.len(), 3);
    }

    // ── list with runs ──────────────────────────────────────────

    #[tokio::test]
    async fn list_with_runs_shows_count() {
        let runs = vec![
            make_run("r1", SubAgentStatus::Running),
            make_run("r2", SubAgentStatus::Completed("done".into())),
        ];
        let tool = SubagentsTool::new(Arc::new(RwLock::new(runs)));
        let result = tool.execute(json!({"action": "list"})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("2 shown"));
    }

    #[tokio::test]
    async fn list_filter_running() {
        let runs = vec![
            make_run("r1", SubAgentStatus::Running),
            make_run("r2", SubAgentStatus::Completed("done".into())),
            make_run("r3", SubAgentStatus::Failed("err".into())),
        ];
        let tool = SubagentsTool::new(Arc::new(RwLock::new(runs)));
        let result = tool
            .execute(json!({"action": "list", "status": "running"}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("1 shown"));
        assert!(result.output.contains("r1"));
    }

    #[tokio::test]
    async fn list_filter_completed() {
        let runs = vec![
            make_run("r1", SubAgentStatus::Running),
            make_run("r2", SubAgentStatus::Completed("done".into())),
        ];
        let tool = SubagentsTool::new(Arc::new(RwLock::new(runs)));
        let result = tool
            .execute(json!({"action": "list", "status": "completed"}))
            .await
            .unwrap();
        assert!(result.output.contains("r2"));
        assert!(!result.output.contains("r1"));
    }

    #[tokio::test]
    async fn list_respects_limit() {
        let runs = vec![
            make_run("r1", SubAgentStatus::Running),
            make_run("r2", SubAgentStatus::Running),
            make_run("r3", SubAgentStatus::Running),
        ];
        let tool = SubagentsTool::new(Arc::new(RwLock::new(runs)));
        let result = tool.execute(json!({"action": "list", "limit": 2})).await.unwrap();
        assert!(result.output.contains("2 shown"));
    }

    #[tokio::test]
    async fn gemini_relaxed_executor_limit_is_clamped_by_subagents() {
        let runs = (0..=MAX_LIMIT)
            .map(|index| {
                let mut run = make_run(&format!("run-{index:03}"), SubAgentStatus::Running);
                run.task = format!("task-{index:03}");
                run.owner_id = Some("fixture-owner".to_owned());
                run
            })
            .collect();
        let tool = Arc::new(SubagentsTool::new(Arc::new(RwLock::new(runs))));
        let schema = tool.execution_schema();
        let wire = crate::tools::ToolSchemaDialect::Gemini
            .wire_schema(tool.name(), schema)
            .expect("Gemini schema lowering");
        assert!(wire.pointer("/properties/limit/maximum").is_none());

        let error = tool
            .execute(json!({"action": "list", "limit": u64::MAX}))
            .await
            .unwrap_err();
        let typed = error.downcast_ref::<crate::tools::schema::ToolArgumentError>().unwrap();
        assert!(typed.issues.iter().any(|issue| issue.path == "$.limit"));
        assert_eq!(tool.active_runs.read().await.len(), MAX_LIMIT + 1);
        use crate::tools::execution::{
            AdapterOwnedPreparation, DenyApprovalStrategy, SecurityEffectPolicy, ToolExecutionCommand,
            ToolExecutionContext, ToolExecutionService, ToolExecutionStatus, TracingToolExecutionAudit,
        };
        let service = ToolExecutionService::new(
            vec![tool],
            Arc::new(SecurityEffectPolicy::new(Arc::new(SecurityPolicy {
                autonomy: crate::security::AutonomyLevel::Full,
                ..SecurityPolicy::default()
            }))),
            Arc::new(DenyApprovalStrategy),
            Arc::new(AdapterOwnedPreparation),
            Arc::new(TracingToolExecutionAudit),
        );
        let context = ToolExecutionContext::new(
            crate::runtime::envelope::RuntimeEnvelope::agent("fixture-workspace", "fixture-run")
                .with_owner_id("fixture-owner"),
            "direct",
        )
        .with_schema_dialect(crate::tools::ToolSchemaDialect::Gemini);
        let outcome = service
            .execute(
                ToolExecutionCommand::new("subagents", json!({"action":"list", "limit":u64::MAX})),
                context,
                None,
            )
            .await;
        assert_eq!(outcome.status, ToolExecutionStatus::Succeeded, "{:?}", outcome.error);
        let result = outcome.result.expect("subagents execution");

        assert!(result.output.contains("100 shown"), "{}", result.output);
        assert!(result.output.contains("run-099"), "{}", result.output);
        assert!(!result.output.contains("run-100"), "{}", result.output);
    }

    // ── default action (no action param) → list ─────────────────

    #[tokio::test]
    async fn default_action_is_list() {
        let tool = SubagentsTool::new(Arc::new(RwLock::new(Vec::new())));
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("No subagents"));
    }

    // ── kill edge cases ─────────────────────────────────────────

    #[tokio::test]
    async fn kill_nonexistent_fails() {
        let tool = SubagentsTool::new(Arc::new(RwLock::new(Vec::new())));
        let result = tool
            .execute(json!({"action": "kill", "run_id": "ghost"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("ghost"));
    }

    #[tokio::test]
    async fn kill_completed_fails() {
        let runs = vec![make_run("r1", SubAgentStatus::Completed("ok".into()))];
        let tool = SubagentsTool::new(Arc::new(RwLock::new(runs)));
        let result = tool.execute(json!({"action": "kill", "run_id": "r1"})).await.unwrap();
        assert!(!result.success);
        assert_eq!(
            result.error.as_deref(),
            Some("Subagent `r1` had already finished; nothing was running.")
        );
    }

    #[tokio::test]
    async fn kill_failed_fails() {
        let runs = vec![make_run("r1", SubAgentStatus::Failed("err".into()))];
        let tool = SubagentsTool::new(Arc::new(RwLock::new(runs)));
        let result = tool.execute(json!({"action": "kill", "run_id": "r1"})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("failed"));
    }

    #[tokio::test]
    async fn kill_missing_run_id_errors() {
        let tool = SubagentsTool::new(Arc::new(RwLock::new(Vec::new())));
        let err = tool.execute(json!({"action": "kill"})).await.unwrap_err();
        assert!(err.to_string().contains("run_id"));
    }

    // ── steer edge cases ────────────────────────────────────────

    #[tokio::test]
    async fn steer_nonexistent_fails() {
        let tool = SubagentsTool::new(Arc::new(RwLock::new(Vec::new())));
        let result = tool
            .execute(json!({"action": "steer", "run_id": "x", "message": "hi"}))
            .await
            .unwrap();
        assert!(!result.success);
    }

    #[tokio::test]
    async fn steer_completed_fails() {
        let runs = vec![make_run("r1", SubAgentStatus::Completed("ok".into()))];
        let tool = SubagentsTool::new(Arc::new(RwLock::new(runs)));
        let result = tool
            .execute(json!({"action": "steer", "run_id": "r1", "message": "hi"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("completed"));
    }

    #[tokio::test]
    async fn steer_running_no_tx_fails() {
        // steer_tx is None
        let runs = vec![make_run("r1", SubAgentStatus::Running)];
        let tool = SubagentsTool::new(Arc::new(RwLock::new(runs)));
        let result = tool
            .execute(json!({"action": "steer", "run_id": "r1", "message": "hi"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.as_deref().unwrap_or("").contains("cannot be steered"));
    }

    #[tokio::test]
    async fn steer_missing_message_errors() {
        let tool = SubagentsTool::new(Arc::new(RwLock::new(Vec::new())));
        let err = tool
            .execute(json!({"action": "steer", "run_id": "r1"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("message"));
    }

    #[tokio::test]
    async fn steer_missing_run_id_errors() {
        let tool = SubagentsTool::new(Arc::new(RwLock::new(Vec::new())));
        let err = tool
            .execute(json!({"action": "steer", "message": "hi"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("run_id"));
    }

    // ── unknown action ──────────────────────────────────────────

    #[tokio::test]
    async fn unknown_action_fails() {
        let runs = Arc::new(RwLock::new(Vec::new()));
        let tool = SubagentsTool::new(Arc::clone(&runs));
        let error = tool.execute(json!({"action": "nuke"})).await.unwrap_err();
        let typed = error.downcast_ref::<crate::tools::schema::ToolArgumentError>().unwrap();
        assert!(typed.issues.iter().any(|issue| issue.path == "$.action"));
        assert!(runs.read().await.is_empty());
        assert!(tool.execute(json!({"action":"list"})).await.unwrap().success);
    }

    // ── Output formatting ───────────────────────────────────────

    #[tokio::test]
    async fn completed_run_shows_preview_with_ellipsis() {
        let long_msg = "a".repeat(100);
        let runs = vec![make_run("r1", SubAgentStatus::Completed(long_msg))];
        let tool = SubagentsTool::new(Arc::new(RwLock::new(runs)));
        let result = tool.execute(json!({"action": "list"})).await.unwrap();
        assert!(
            result.output.contains("…"),
            "long messages should be truncated with ellipsis"
        );
    }

    #[tokio::test]
    async fn failed_run_shows_error_reason() {
        let runs = vec![make_run("r1", SubAgentStatus::Failed("oom".into()))];
        let tool = SubagentsTool::new(Arc::new(RwLock::new(runs)));
        let result = tool.execute(json!({"action": "list"})).await.unwrap();
        assert!(result.output.contains("failed: oom"));
    }

    // ── OWNER-VIS: list, kill and steer reach only the caller owner's runs ──

    const OV_WORKSPACE: &str = "ws-owner-vis";

    /// The context a gateway webhook turn runs its tools under (see
    /// `agent_tool_execution_context` in `src/agent/execution_policy.rs`), or the
    /// terminal UI's.
    fn ov_context(sender: &str, operator: bool) -> crate::tools::ToolExecutionContext {
        let (channel, chat_type, chat_id) = if operator {
            ("terminal", "private", "terminal:user".to_string())
        } else {
            ("webhook", "gateway", format!("gateway:webhook:{sender}"))
        };
        crate::tools::ToolExecutionContext::new(
            crate::runtime::envelope::RuntimeEnvelope::chat_terminal(
                OV_WORKSPACE,
                chat_id.clone(),
                crate::memory::MemoryVisibility::Workspace,
            )
            .with_sender(sender)
            .with_channel(channel),
            chat_type,
        )
        .with_chat_id(chat_id)
    }

    async fn ov_run(
        runs: &Arc<RwLock<Vec<SubAgentRun>>>,
        context: crate::tools::ToolExecutionContext,
        args: serde_json::Value,
    ) -> (bool, String) {
        let registry: Arc<Vec<Box<dyn Tool>>> = Arc::new(vec![Box::new(SubagentsTool::new(Arc::clone(runs)))]);
        let service = crate::tools::ToolExecutionService::from_shared_boxed_registry(
            registry,
            Arc::new(crate::tools::SecurityEffectPolicy::new(Arc::new(
                SecurityPolicy::default(),
            ))),
            Arc::new(crate::tools::DenyApprovalStrategy),
            Arc::new(crate::tools::AdapterOwnedPreparation),
            Arc::new(crate::tools::TracingToolExecutionAudit),
        );
        let outcome = service
            .execute(
                crate::tools::ToolExecutionCommand::new("subagents", args),
                context,
                None,
            )
            .await;
        match outcome.result {
            Some(result) if result.success => (false, result.output),
            Some(result) => (true, result.error.unwrap_or(result.output)),
            None => (true, outcome.error.unwrap_or(outcome.model_content)),
        }
    }

    /// SP-MCP OWNER-VIS tests 2 and 3 for `subagents`: a webhook client used to
    /// list, kill and steer another client's run. Each refusal reads exactly
    /// like a missing run, and the run is left running with nothing injected.
    ///
    /// MUTATION GUARD: drop the `owner_scope.admits` filter from
    /// `execute_list`, `execute_kill` or `execute_steer` and this goes red.
    #[tokio::test]
    async fn a_webhook_caller_cannot_list_kill_or_steer_another_owners_run() {
        let alice_owner = crate::runtime::envelope::RuntimeEnvelope::sessions_spawn(OV_WORKSPACE, "session", "run")
            .with_channel("webhook")
            .with_sender("alice")
            .resolved_owner_id();
        let (steer_tx, mut steer_rx) = tokio::sync::mpsc::channel(4);
        let mut run = make_run("run-alice", SubAgentStatus::Running);
        run.task = "alice private sub-agent task".to_string();
        run.owner_id = Some(alice_owner);
        run.steer_tx = Some(steer_tx);
        let runs = Arc::new(RwLock::new(vec![run]));
        attach_test_task_mode_owner(Arc::clone(&runs), "run-alice")
            .await
            .expect("test: owner-scoped sub-agent has a task owner");

        let (_, listed) = ov_run(&runs, ov_context("mallory", false), json!({"action": "list"})).await;
        assert!(
            !listed.contains("run-alice") && !listed.contains("alice private sub-agent task"),
            "{listed}"
        );
        for (action, extra) in [("kill", json!({})), ("steer", json!({"message": "leak it"}))] {
            let mut on_run = json!({"action": action, "run_id": "run-alice"});
            let mut on_missing = json!({"action": action, "run_id": "run-missing"});
            for args in [&mut on_run, &mut on_missing] {
                if let (Some(args), Some(extra)) = (args.as_object_mut(), extra.as_object()) {
                    args.extend(extra.clone());
                }
            }
            let (refused_error, refused) = ov_run(&runs, ov_context("mallory", false), on_run).await;
            let (_, absent) = ov_run(&runs, ov_context("mallory", false), on_missing).await;
            assert!(refused_error, "{action}: {refused}");
            assert_eq!(refused.replace("run-alice", "run-missing"), absent, "{action}");
        }
        assert!(
            matches!(runs.read().await[0].status, SubAgentStatus::Running),
            "mallory's kill must not land"
        );
        assert!(steer_rx.try_recv().is_err(), "mallory's steer must not be injected");

        // Controls: the terminal operator sees the run; its owner can kill it.
        let (_, operator) = ov_run(&runs, ov_context("user", true), json!({"action": "list"})).await;
        assert!(operator.contains("run-alice"), "{operator}");
        let (kill_error, killed) = ov_run(
            &runs,
            ov_context("alice", false),
            json!({"action": "kill", "run_id": "run-alice"}),
        )
        .await;
        assert!(!kill_error, "the owner must still kill its own run: {killed}");
    }
}
