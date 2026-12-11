//! sessions_history — view conversation log of a sub-agent run.
//!
//! Exposes the `history` action from `sessions_spawn` as a dedicated standalone tool,
//! aligning with OpenClaw's `sessions_history` tool interface.
//!
//! Usage: sessions_history(run_id="...", limit=50)

use super::sessions_read_model::{self, RecoveredRunHistory, RecoveredTaskStatus};
use super::sessions_spawn::{SubAgentRun, SubAgentStatus};
use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::memory::Memory;
use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::RwLock;

const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 500;

/// Tool that retrieves the conversation history of a spawned sub-agent run.
pub struct SessionsHistoryTool {
    active_runs: Arc<RwLock<Vec<SubAgentRun>>>,
    memory: Option<Arc<dyn Memory>>,
    workspace_id: String,
}

impl SessionsHistoryTool {
    pub fn new(active_runs: Arc<RwLock<Vec<SubAgentRun>>>) -> Self {
        Self {
            active_runs,
            memory: None,
            workspace_id: String::new(),
        }
    }

    pub fn with_shared_memory(mut self, memory: Arc<dyn Memory>, workspace_id: impl Into<String>) -> Self {
        self.memory = Some(memory);
        self.workspace_id = workspace_id.into();
        self
    }

    fn workspace_id(&self) -> &str {
        if self.workspace_id.is_empty() {
            "/tmp"
        } else {
            &self.workspace_id
        }
    }
}

#[async_trait]
impl Tool for SessionsHistoryTool {
    fn name(&self) -> &str {
        "sessions_history"
    }

    fn description(&self) -> &str {
        "View the conversation history (message log) of a sub-agent run. \
         Returns timestamped role/content entries for the given run_id. \
         Use sessions_list to find run IDs."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "run_id": {
                    "type": "string",
                    "description": "The run ID of the sub-agent to inspect (from sessions_spawn or sessions_list)."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 500,
                    "description": "Maximum number of history entries to return (default 50)."
                }
            },
            "required": ["run_id"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let memory_view = crate::memory::active_view::select_optional(&self.memory);
        let run_id = match args.get("run_id").and_then(|v| v.as_str()) {
            Some(v) if !v.trim().is_empty() => v,
            _ => {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some("Missing 'run_id' parameter".to_string()),
                });
            }
        };

        let limit = super::limits::bounded_limit(&args, "limit", DEFAULT_LIMIT, MAX_LIMIT);

        // C03 / V02-R4: see `sessions_list` — an externally authenticated caller
        // only reaches the registry entries its own owner registered. Anything
        // else falls through to the owner-qualified memory read model.
        let owner_scope = sessions_read_model::RunOwnerScope::from_args(&args);
        let runs = self.active_runs.read().await;
        let Some(run) = runs
            .iter()
            .find(|r| r.id == run_id && owner_scope.admits(r.owner_id.as_deref(), r.agent_partition.as_ref()))
        else {
            drop(runs);
            if let Some(history) = sessions_read_model::recover_run_history(
                memory_view.as_ref(),
                self.workspace_id(),
                &args,
                run_id,
                limit,
            )
            .await?
            {
                return Ok(ToolResult {
                    success: true,
                    output: format_recovered_history(run_id, &history, limit),
                    error: None,
                });
            }
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("No run found with ID `{run_id}`.")),
            });
        };

        let entries = run.history.read().await;

        // A process-mode run keeps no in-process transcript: once it has ended,
        // its durable rows (read inside the caller's partition) are its history.
        if entries.is_empty()
            && matches!(
                run.status,
                SubAgentStatus::Completed(_) | SubAgentStatus::Failed(_) | SubAgentStatus::Cancelled(_)
            )
        {
            drop(entries);
            drop(runs);
            if let Some(history) = sessions_read_model::recover_run_history(
                memory_view.as_ref(),
                self.workspace_id(),
                &args,
                run_id,
                limit,
            )
            .await?
            {
                return Ok(ToolResult {
                    success: true,
                    output: format_recovered_history(run_id, &history, limit),
                    error: None,
                });
            }
            return Ok(ToolResult {
                success: true,
                output: format!("No history entries for run `{run_id}` (ended; no durable history was found)."),
                error: None,
            });
        }

        if entries.is_empty() {
            let status = match &run.status {
                SubAgentStatus::Running => "still running, no history captured yet",
                SubAgentStatus::AwaitingInput { .. } => "awaiting approval, no history captured yet",
                SubAgentStatus::Completed(_) => "completed but history is empty",
                SubAgentStatus::Failed(_) => "failed, history may be incomplete",
                SubAgentStatus::Cancelled(_) => "cancelled, history may be incomplete",
            };
            return Ok(ToolResult {
                success: true,
                output: format!("No history entries for run `{run_id}` ({status})."),
                error: None,
            });
        }

        let total = entries.len();
        let lines: Vec<String> = entries
            .iter()
            .take(limit)
            .map(|e| {
                let ts = e.timestamp.format("%H:%M:%S").to_string();
                let preview: String = e.content.chars().take(200).collect();
                let ellipsis = if e.content.len() > 200 { "…" } else { "" };
                format!("[{ts}] **{}**: {}{}", e.role, preview, ellipsis)
            })
            .collect();

        let shown = lines.len();
        let truncated_note = if shown < total {
            format!(" (showing {shown}/{total}; increase `limit` to see more)")
        } else {
            String::new()
        };

        Ok(ToolResult {
            success: true,
            output: format!(
                "Conversation history for sub-agent `{run_id}` ({total} entries){truncated_note}:\n\n{}",
                lines.join("\n\n")
            ),
            error: None,
        })
    }
    fn tier(&self) -> ToolTier {
        ToolTier::Extended
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Automation]
    }
}

fn format_recovered_history(run_id: &str, history: &RecoveredRunHistory, limit: usize) -> String {
    if !history.messages.is_empty() {
        let total = history.messages.len();
        let lines = history
            .messages
            .iter()
            .take(limit)
            .map(|event| {
                let preview: String = event.content.chars().take(200).collect();
                let ellipsis = if event.content.len() > 200 { "…" } else { "" };
                format!(
                    "[{}] **{}** {}: {}{}",
                    event.created_at, event.role, event.source, preview, ellipsis
                )
            })
            .collect::<Vec<_>>();
        return format!(
            "Recovered conversation history for sub-agent `{run_id}` from memory ({total} entries):\n\n{}",
            lines.join("\n\n")
        );
    }

    let status = match history.run.status {
        RecoveredTaskStatus::Running => "running",
        RecoveredTaskStatus::Completed => "completed",
        RecoveredTaskStatus::Failed => "failed",
        RecoveredTaskStatus::Cancelled => "cancelled",
    };
    let task = history.run.task.as_deref().unwrap_or("(task unavailable)");
    let detail = history
        .run
        .status_detail
        .as_deref()
        .unwrap_or(history.run.last_event_type.as_str());
    format!(
        "Recovered task ledger for `{run_id}` from memory:\n\n\
         status: {status}\n\
         task: {task}\n\
         last_event: {} at {}\n\
         detail: {detail}",
        history.run.last_event_type, history.run.last_event_at
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryEventInput, MemoryFabric, MemoryVisibility, MessageEventScope, SqliteMemory};
    use crate::tools::sessions_spawn::{HistoryEntry, SubAgentRun, SubAgentStatus};
    use chrono::Utc;

    fn make_run(id: &str, status: SubAgentStatus, entries: Vec<HistoryEntry>) -> SubAgentRun {
        SubAgentRun {
            agent_partition: None,
            progress: crate::agent::idle::child_beat(),
            batch_id: None,
            id: id.to_string(),
            task: "test task".to_string(),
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
            history: Arc::new(RwLock::new(entries)),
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

    fn make_entry(role: &str, content: &str) -> HistoryEntry {
        HistoryEntry {
            role: role.to_string(),
            content: content.to_string(),
            timestamp: Utc::now(),
        }
    }

    fn owned_run(id: &str, owner_id: Option<&str>, entries: Vec<HistoryEntry>) -> SubAgentRun {
        let mut run = make_run(id, SubAgentStatus::Running, entries);
        run.owner_id = owner_id.map(str::to_string);
        run
    }

    /// C03 / V02-R4, fail-closed half: an owner-isolated caller with no usable
    /// owner id must not reach any registry run, even when it names the run id
    /// exactly, and must not learn its transcript.
    #[tokio::test]
    async fn c03_an_owner_isolated_caller_without_an_owner_id_finds_no_registry_run() {
        let runs = Arc::new(RwLock::new(vec![
            owned_run(
                "run-a",
                Some("owner:ws:agent:issuer-a:subject"),
                vec![make_entry("user", "issuer-a-secret")],
            ),
            owned_run("run-unowned", None, vec![make_entry("user", "unowned-secret")]),
        ]));
        let tool = SessionsHistoryTool::new(runs);

        for (label, scope) in [
            ("absent owner id", json!({ "owner_isolated": true })),
            ("blank owner id", json!({ "owner_isolated": true, "owner_id": "   " })),
        ] {
            for (run_id, secret) in [("run-a", "issuer-a-secret"), ("run-unowned", "unowned-secret")] {
                let result = tool
                    .execute(json!({
                        "run_id": run_id,
                        "_prx_scope": scope,
                        "_prx_scope_vouched": true,
                    }))
                    .await
                    .expect("test: scoped history");
                assert!(!result.success, "{label}: `{run_id}` must not be reachable: {result:?}");
                assert!(
                    !result.output.contains(secret),
                    "{label}: `{run_id}` transcript must not leak: {}",
                    result.output
                );
            }
        }
    }

    #[test]
    fn name_and_description() {
        let runs = Arc::new(RwLock::new(Vec::new()));
        let tool = SessionsHistoryTool::new(runs);
        assert_eq!(tool.name(), "sessions_history");
        assert!(!tool.description().is_empty(), "expected a non-empty value");
    }

    #[tokio::test]
    async fn missing_run_id_returns_error() {
        let runs = Arc::new(RwLock::new(Vec::new()));
        let tool = SessionsHistoryTool::new(runs);
        let result = tool.execute(json!({})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap_or_default().contains("Missing 'run_id'"));
    }

    #[tokio::test]
    async fn unknown_run_id_returns_error() {
        let runs = Arc::new(RwLock::new(Vec::new()));
        let tool = SessionsHistoryTool::new(runs);
        let result = tool.execute(json!({"run_id": "nonexistent"})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap_or_default().contains("No run found"));
    }

    #[tokio::test]
    async fn empty_history_returns_status_message() {
        let run = make_run("run-1", SubAgentStatus::Running, vec![]);
        let runs = Arc::new(RwLock::new(vec![run]));
        let tool = SessionsHistoryTool::new(runs);
        let result = tool.execute(json!({"run_id": "run-1"})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("No history entries"));
        assert!(result.output.contains("still running"));
    }

    #[tokio::test]
    async fn returns_history_entries() {
        let entries = vec![
            make_entry("user", "Hello, what is 2+2?"),
            make_entry("assistant", "The answer is 4."),
        ];
        let run = make_run("run-2", SubAgentStatus::Completed("done".into()), entries);
        let runs = Arc::new(RwLock::new(vec![run]));
        let tool = SessionsHistoryTool::new(runs);
        let result = tool.execute(json!({"run_id": "run-2"})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("user"));
        assert!(result.output.contains("Hello, what is 2+2?"));
        assert!(result.output.contains("assistant"));
        assert!(result.output.contains("The answer is 4"));
        assert!(result.output.contains("2 entries"));
    }

    #[tokio::test]
    async fn limit_truncates_output() {
        let entries: Vec<HistoryEntry> = (0..20).map(|i| make_entry("user", &format!("message {i}"))).collect();
        let run = make_run("run-3", SubAgentStatus::Completed("done".into()), entries);
        let runs = Arc::new(RwLock::new(vec![run]));
        let tool = SessionsHistoryTool::new(runs);
        let result = tool.execute(json!({"run_id": "run-3", "limit": 5})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("showing 5/20"));
    }

    #[tokio::test]
    async fn gemini_relaxed_executor_limit_is_clamped_by_sessions_history() {
        let entries = (0..=MAX_LIMIT)
            .map(|index| make_entry("user", &format!("entry-{index:03}")))
            .collect();
        let run = make_run("bounded-history", SubAgentStatus::Completed("done".into()), entries);
        let tool = SessionsHistoryTool::new(Arc::new(RwLock::new(vec![run])));
        let schema = tool.parameters_schema();
        let wire = crate::tools::ToolSchemaDialect::Gemini
            .wire_schema(tool.name(), &schema)
            .expect("Gemini schema lowering");
        assert!(wire.pointer("/properties/limit/maximum").is_none());

        let result = tool
            .execute(json!({"run_id": "bounded-history", "limit": u64::MAX}))
            .await
            .expect("sessions_history execution");

        assert!(result.output.contains("showing 500/501"), "{}", result.output);
        assert!(result.output.contains("entry-499"), "{}", result.output);
        assert!(!result.output.contains("entry-500"), "{}", result.output);
    }

    #[tokio::test]
    async fn recovers_history_from_memory_when_runtime_registry_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let fabric = MemoryFabric::new(memory.clone(), "/tmp");
        let scope = MessageEventScope::new("sessions_spawn", MemoryVisibility::Workspace)
            .with_session_key("test-session")
            .with_run_id("mem-run-1");
        fabric
            .record_inbound_user_message(scope.clone(), "do durable work", None, None)
            .await
            .unwrap();
        fabric
            .record_worker_result(scope.clone(), "durable result", None)
            .await
            .unwrap();
        memory
            .append_memory_event(MemoryEventInput {
                agent_partition: None,
                owner_id: None,
                event_id: None,
                workspace_id: "/tmp".to_string(),
                event_type: "task.spawned".to_string(),
                subject_table: "tasks".to_string(),
                subject_id: "mem-run-1".to_string(),
                session_key: Some("test-session".to_string()),
                run_id: None,
                parent_run_id: None,
                agent_id: None,
                persona_id: None,
                visibility: MemoryVisibility::Workspace,
                payload_json: Some(json!({"task": "do durable work"}).to_string()),
            })
            .await
            .unwrap();
        memory
            .append_memory_event(MemoryEventInput {
                agent_partition: None,
                owner_id: None,
                event_id: None,
                workspace_id: "/tmp".to_string(),
                event_type: "task.completed".to_string(),
                subject_table: "tasks".to_string(),
                subject_id: "mem-run-1".to_string(),
                session_key: Some("test-session".to_string()),
                run_id: None,
                parent_run_id: None,
                agent_id: None,
                persona_id: None,
                visibility: MemoryVisibility::Workspace,
                payload_json: Some(json!({"result_preview": "durable result"}).to_string()),
            })
            .await
            .unwrap();

        let tool = SessionsHistoryTool::new(Arc::new(RwLock::new(Vec::new()))).with_shared_memory(memory, "/tmp");
        let result = tool.execute(json!({"run_id": "mem-run-1"})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("Recovered conversation history"));
        assert!(result.output.contains("do durable work"));
        assert!(result.output.contains("durable result"));
    }
}
