//! session_status — show current agent session/runtime status.
//!
//! Returns information about the current agent session: model, provider,
//! channel(s), uptime, and counts of active/completed/failed sub-agents.
//! Aligns with OpenClaw's `session_status` tool (📊 session_status).

use super::sessions_read_model::{self, RecoveredTaskStatus};
use super::sessions_spawn::{SubAgentRun, SubAgentStatus};
use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::memory::Memory;
use async_trait::async_trait;
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;

/// Tool that reports the current session's runtime status.
pub struct SessionStatusTool {
    /// Shared active-runs registry (from sessions_spawn).
    active_runs: Arc<RwLock<Vec<SubAgentRun>>>,
    /// Name of the current provider (e.g. "openai", "anthropic").
    provider_name: String,
    /// Current model identifier (e.g. "gpt-4o", "claude-3-5-sonnet").
    model: String,
    /// Names of active channels (e.g. ["signal"]).
    channels: Vec<String>,
    /// Server startup time for uptime calculation.
    started_at: Instant,
    memory: Option<Arc<dyn Memory>>,
    workspace_id: String,
}

impl SessionStatusTool {
    pub fn new(
        active_runs: Arc<RwLock<Vec<SubAgentRun>>>,
        provider_name: impl Into<String>,
        model: impl Into<String>,
        channels: Vec<String>,
    ) -> Self {
        // The model reads this label; a `custom:` URL may carry
        // `user:password@`, which it must not see.
        let provider_name = provider_name.into();
        let provider_name = crate::providers::redact_endpoint_userinfo(&provider_name).into_owned();
        Self {
            active_runs,
            provider_name,
            model: model.into(),
            channels,
            started_at: Instant::now(),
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

    fn format_uptime(elapsed_secs: u64) -> String {
        if elapsed_secs < 60 {
            format!("{elapsed_secs}s")
        } else if elapsed_secs < 3600 {
            format!("{}m {}s", elapsed_secs / 60, elapsed_secs % 60)
        } else {
            format!("{}h {}m", elapsed_secs / 3600, (elapsed_secs % 3600) / 60)
        }
    }
}

#[async_trait]
impl Tool for SessionStatusTool {
    fn name(&self) -> &str {
        "session_status"
    }

    fn description(&self) -> &str {
        "Show current agent session status: model, provider, active channels, uptime, \
         and sub-agent run counts. Use for session-level diagnostics (📊 session_status)."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {},
            "required": []
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let memory_view = crate::memory::active_view::select_optional(&self.memory);
        let uptime_secs = self.started_at.elapsed().as_secs();
        let uptime_str = Self::format_uptime(uptime_secs);

        // C03 / V02-R4: see `sessions_list` — an externally authenticated caller
        // only counts the registry entries its own owner registered, so the
        // numbers in this card cannot report another owner's fan-out.
        let owner_scope = sessions_read_model::RunOwnerScope::from_args(&args);
        let all_runs = self.active_runs.read().await;
        let runs = all_runs
            .iter()
            .filter(|run| owner_scope.admits(run.owner_id.as_deref(), run.agent_partition.as_ref()))
            .collect::<Vec<_>>();
        let active_ids = runs.iter().map(|run| run.id.clone()).collect::<HashSet<_>>();
        let running_count = runs
            .iter()
            .filter(|r| matches!(r.status, SubAgentStatus::Running))
            .count();
        let completed_count = runs
            .iter()
            .filter(|r| matches!(r.status, SubAgentStatus::Completed(_)))
            .count();
        let failed_count = runs
            .iter()
            .filter(|r| matches!(r.status, SubAgentStatus::Failed(_)))
            .count();
        let cancelled_count = runs
            .iter()
            .filter(|r| matches!(r.status, SubAgentStatus::Cancelled(_)))
            .count();
        let runtime_count = runs.len();
        let delegation = runs
            .iter()
            .filter_map(|run| {
                run.delegation.as_ref().map(|grant| {
                    format!(
                        "{}: requested={}, remaining_depth={}, provider={}, model={}, max_cost_cents={}",
                        run.id,
                        grant.requested,
                        grant.remaining_depth,
                        grant.provider,
                        grant.model,
                        grant.max_cost_cents
                    )
                })
            })
            .collect::<Vec<_>>();
        drop(runs);
        drop(all_runs);

        let recovered = sessions_read_model::recover_task_runs(memory_view.as_ref(), self.workspace_id(), &args, 100)
            .await?
            .into_iter()
            .filter(|run| !active_ids.contains(&run.run_id))
            .collect::<Vec<_>>();
        let recovered_running = recovered
            .iter()
            .filter(|run| matches!(run.status, RecoveredTaskStatus::Running))
            .count();
        let recovered_completed = recovered
            .iter()
            .filter(|run| matches!(run.status, RecoveredTaskStatus::Completed))
            .count();
        let recovered_failed = recovered
            .iter()
            .filter(|run| matches!(run.status, RecoveredTaskStatus::Failed))
            .count();
        let recovered_cancelled = recovered
            .iter()
            .filter(|run| matches!(run.status, RecoveredTaskStatus::Cancelled))
            .count();
        // Shown only when a run was cancelled, so the line keeps its previous
        // shape otherwise.
        let cancelled = match cancelled_count + recovered_cancelled {
            0 => String::new(),
            count => format!(", {count} cancelled"),
        };
        let total_count = runtime_count + recovered.len();

        let channels_str = if self.channels.is_empty() {
            "none".to_string()
        } else {
            self.channels.join(", ")
        };

        let mut output = format!(
            "📊 Session Status\n\
             ─────────────────\n\
             Model:     {}\n\
             Provider:  {}\n\
             Channels:  {}\n\
             Uptime:    {}\n\
             \n\
             Sub-agents/tasks: {} total ({} running, {} completed, {} failed{}; {} memory-backed recovered)",
            self.model,
            self.provider_name,
            channels_str,
            uptime_str,
            total_count,
            running_count + recovered_running,
            completed_count + recovered_completed,
            failed_count + recovered_failed,
            cancelled,
            recovered.len(),
        );
        if !delegation.is_empty() {
            output.push_str("\nDelegation grants:\n");
            output.push_str(&delegation.join("\n"));
        }

        if self.memory.as_ref().is_some_and(|memory| memory.name() == "sqlite")
            && !self.workspace_id.is_empty()
            && let Some(caller) = crate::tools::execution::current_child_call_context()
        {
            caller.verify_tool("session_status")?;
            let owner = caller.context().envelope.resolved_owner_id();
            let session = caller.context().envelope.session_key.clone();
            let workspace = self.workspace_id.clone();
            let workspace_dir = self
                .memory
                .as_ref()
                .and_then(|memory| memory.workspace_dir())
                .unwrap_or_else(|| std::path::PathBuf::from(&workspace));
            let rows = crate::runtime::blocking::spawn_blocking(move || {
                crate::memory::SqliteMemory::new(&workspace_dir)?.mailbox_send_status(&workspace, &owner, &session)
            })
            .await??;
            if !rows.is_empty() {
                output.push_str("\nMessage outbox: ");
                output.push_str(&serde_json::to_string(&rows)?);
            }
        }
        Ok(ToolResult {
            success: true,
            output,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryEventInput, MemoryVisibility, SqliteMemory};
    use crate::tools::sessions_spawn::SubAgentStatus;
    use chrono::Utc;

    fn make_tool_with_runs(runs: Vec<SubAgentRun>) -> SessionStatusTool {
        SessionStatusTool::new(
            Arc::new(RwLock::new(runs)),
            "anthropic",
            "claude-3-5-sonnet",
            vec!["signal".to_string()],
        )
    }

    #[test]
    fn name_and_description() {
        let tool = make_tool_with_runs(vec![]);
        assert_eq!(tool.name(), "session_status");
        assert!(!tool.description().is_empty(), "expected a non-empty value");
    }

    #[test]
    fn format_uptime_seconds() {
        assert_eq!(SessionStatusTool::format_uptime(45), "45s");
    }

    #[test]
    fn format_uptime_minutes() {
        assert_eq!(SessionStatusTool::format_uptime(125), "2m 5s");
    }

    #[test]
    fn format_uptime_hours() {
        assert_eq!(SessionStatusTool::format_uptime(7200), "2h 0m");
    }

    #[tokio::test]
    async fn returns_status_with_no_runs() {
        let tool = make_tool_with_runs(vec![]);
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("claude-3-5-sonnet"));
        assert!(result.output.contains("anthropic"));
        assert!(result.output.contains("signal"));
        assert!(result.output.contains("0 total"));
    }

    /// R-C0f N-2: the model reads this output, and a `custom:` provider URL
    /// may carry `user:password@`. The endpoint stays recognisable; the
    /// userinfo does not reach the model.
    #[tokio::test]
    async fn the_provider_is_shown_to_the_model_without_url_userinfo() {
        let tool = SessionStatusTool::new(
            Arc::new(RwLock::new(vec![])),
            "custom:https://alice:SECRET-fixture-pw@internal.invalid:8443/v1",
            "fixture-model",
            vec![],
        );
        let result = tool.execute(json!({})).await.expect("test: status renders");
        assert!(
            result
                .output
                .contains("custom:https://[redacted]@internal.invalid:8443/v1"),
            "{}",
            result.output
        );
        assert!(!result.output.contains("SECRET-fixture-pw"), "{}", result.output);
        assert!(!result.output.contains("alice"), "{}", result.output);
    }

    /// R-C2BU F-1: every password form the old tokenising redactor split
    /// apart stays out of the output the model reads.
    #[tokio::test]
    async fn hostile_passwords_are_not_shown_to_the_model() {
        for (label, secret) in crate::providers::label_redaction_tests::HOSTILE_USERINFO {
            let tool = SessionStatusTool::new(Arc::new(RwLock::new(vec![])), *label, "fixture-model", vec![]);
            let output = tool.execute(json!({})).await.expect("test: status renders").output;
            assert!(!output.contains(secret), "{label:?}: {output}");
            assert!(!output.contains("alice"), "{label:?}: {output}");
        }
    }

    fn owned_running_run(id: &str, owner_id: Option<&str>) -> SubAgentRun {
        SubAgentRun {
            agent_partition: None,
            progress: crate::agent::idle::child_beat(),
            batch_id: None,
            id: id.into(),
            task: format!("task for {id}"),
            owner_id: owner_id.map(str::to_string),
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
            history: Arc::new(RwLock::new(vec![])),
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

    /// C03 / V02-R4: the status card counts the shared registry. An externally
    /// authenticated caller must not learn another owner's fan-out from it.
    #[tokio::test]
    async fn c03_an_owner_isolated_caller_only_counts_its_own_registry_runs() {
        let tool = make_tool_with_runs(vec![
            owned_running_run("run-a", Some("owner:ws:agent:issuer-a:subject")),
            owned_running_run("run-b", Some("owner:ws:agent:issuer-b:subject")),
            owned_running_run("run-unowned", None),
        ]);

        let scoped = tool
            .execute(json!({
                "_prx_scope": {
                    "owner_id": "owner:ws:agent:issuer-b:subject",
                    "owner_isolated": true,
                },
                "_prx_scope_vouched": true,
            }))
            .await
            .expect("test: scoped status");
        assert!(
            scoped.output.contains("1 total"),
            "only the caller's own run may be counted: {}",
            scoped.output
        );

        let unscoped = tool.execute(json!({})).await.expect("test: unscoped status");
        assert!(
            unscoped.output.contains("3 total"),
            "an in-process caller still counts the whole registry: {}",
            unscoped.output
        );
    }

    #[tokio::test]
    async fn delegation_status_is_confined_to_the_requesting_owner() {
        let mut visible = owned_running_run("prx_visible_run", Some("prx_owner_a"));
        visible.delegation = Some(crate::tools::sessions_spawn::SpawnDelegationStatus {
            requested: true,
            provider: "ollama".to_owned(),
            model: "prx_visible_model".to_owned(),
            remaining_depth: 1,
            max_cost_cents: 7,
            allowed_tools: vec!["sessions_spawn".to_owned()],
        });
        let mut private = owned_running_run("prx_private_run", Some("prx_owner_b"));
        private.delegation = Some(crate::tools::sessions_spawn::SpawnDelegationStatus {
            model: "prx_private_model".to_owned(),
            ..visible.delegation.as_ref().unwrap().clone()
        });
        let tool = make_tool_with_runs(vec![visible, private]);
        let result = tool
            .execute(json!({
                "_prx_scope": {"owner_id": "prx_owner_a", "owner_isolated": true},
                "_prx_scope_vouched": true,
            }))
            .await
            .unwrap();
        assert!(result.output.contains("prx_visible_model"));
        assert!(result.output.contains("requested=true, remaining_depth=1"));
        assert!(!result.output.contains("prx_private_model"));
        assert!(!result.output.contains("prx_private_run"));
        let result = tool
            .execute(json!({
                "_prx_scope": {"owner_isolated": true},
                "_prx_scope_vouched": true,
            }))
            .await
            .unwrap();
        assert!(!result.output.contains("Delegation grants:"));
        assert!(!result.output.contains("prx_visible_model"));
    }

    /// C03 / V02-R4, fail-closed half: an owner-isolated caller with no usable
    /// owner id must count nothing from the shared registry, so the status card
    /// cannot report another owner's fan-out as its own.
    #[tokio::test]
    async fn c03_an_owner_isolated_caller_without_an_owner_id_counts_no_registry_run() {
        let tool = make_tool_with_runs(vec![
            owned_running_run("run-a", Some("owner:ws:agent:issuer-a:subject")),
            owned_running_run("run-b", Some("owner:ws:agent:issuer-b:subject")),
            owned_running_run("run-unowned", None),
        ]);

        for (label, scope) in [
            ("absent owner id", json!({ "owner_isolated": true })),
            ("blank owner id", json!({ "owner_isolated": true, "owner_id": "   " })),
        ] {
            let result = tool
                .execute(json!({ "_prx_scope": scope, "_prx_scope_vouched": true }))
                .await
                .expect("test: scoped status");
            assert!(
                result.output.contains("0 total"),
                "{label}: an isolated caller with no owner id must count nothing: {}",
                result.output
            );
            assert!(
                !result.output.contains("run-a") && !result.output.contains("run-b"),
                "{label}: no run id may appear: {}",
                result.output
            );
        }
    }

    #[tokio::test]
    async fn counts_runs_by_status() {
        let runs = vec![
            SubAgentRun {
                agent_partition: None,
                progress: crate::agent::idle::child_beat(),
                batch_id: None,
                id: "r1".into(),
                task: "t1".into(),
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
                history: Arc::new(RwLock::new(vec![])),
                steer_tx: None,
                parent_run_id: None,
                parent_session_key: None,
                recovered_from_restart: false,
                session_scope_key: "test-session".to_string(),
                spawn_depth: 0,
                delegation: None,
                token_usage_records: Vec::new(),
            },
            SubAgentRun {
                agent_partition: None,
                progress: crate::agent::idle::child_beat(),
                batch_id: None,
                id: "r2".into(),
                task: "t2".into(),
                owner_id: None,
                topic_id: None,
                source_message_event_id: None,
                started_at: Utc::now(),
                finished_at: None,
                status: SubAgentStatus::Completed("done".into()),
                recipient: None,
                channel_name: None,
                abort_handle: None,
                process_control: None,
                task_control: None,
                history: Arc::new(RwLock::new(vec![])),
                steer_tx: None,
                parent_run_id: None,
                parent_session_key: None,
                recovered_from_restart: false,
                session_scope_key: "test-session".to_string(),
                spawn_depth: 0,
                delegation: None,
                token_usage_records: Vec::new(),
            },
            SubAgentRun {
                agent_partition: None,
                progress: crate::agent::idle::child_beat(),
                batch_id: None,
                id: "r3".into(),
                task: "t3".into(),
                owner_id: None,
                topic_id: None,
                source_message_event_id: None,
                started_at: Utc::now(),
                finished_at: None,
                status: SubAgentStatus::Failed("oops".into()),
                recipient: None,
                channel_name: None,
                abort_handle: None,
                process_control: None,
                task_control: None,
                history: Arc::new(RwLock::new(vec![])),
                steer_tx: None,
                parent_run_id: None,
                parent_session_key: None,
                recovered_from_restart: false,
                session_scope_key: "test-session".to_string(),
                spawn_depth: 0,
                delegation: None,
                token_usage_records: Vec::new(),
            },
        ];
        let tool = make_tool_with_runs(runs);
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("3 total"));
        assert!(result.output.contains("1 running"));
        assert!(result.output.contains("1 completed"));
        assert!(result.output.contains("1 failed"));
    }

    #[tokio::test]
    async fn counts_memory_backed_runs_after_runtime_registry_loss() {
        let tmp = tempfile::tempdir().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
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
                payload_json: Some(json!({"task": "durable task"}).to_string()),
            })
            .await
            .unwrap();
        memory
            .append_memory_event(MemoryEventInput {
                agent_partition: None,
                owner_id: None,
                event_id: None,
                workspace_id: "/tmp".to_string(),
                event_type: "task.failed".to_string(),
                subject_table: "tasks".to_string(),
                subject_id: "mem-run-1".to_string(),
                session_key: Some("test-session".to_string()),
                run_id: None,
                parent_run_id: None,
                agent_id: None,
                persona_id: None,
                visibility: MemoryVisibility::Workspace,
                payload_json: Some(json!({"error": "boom"}).to_string()),
            })
            .await
            .unwrap();

        let tool = make_tool_with_runs(vec![]).with_shared_memory(memory, "/tmp");
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("1 total"));
        assert!(result.output.contains("1 failed"));
        assert!(result.output.contains("1 memory-backed recovered"));
    }

    #[tokio::test]
    async fn excludes_cron_job_events_from_subagent_status() {
        let tmp = tempfile::tempdir().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        memory
            .append_memory_event(MemoryEventInput {
                agent_partition: None,
                owner_id: None,
                event_id: None,
                workspace_id: "/tmp".to_string(),
                event_type: "cron.job.created".to_string(),
                subject_table: "tasks".to_string(),
                subject_id: "cron-job-1".to_string(),
                session_key: None,
                run_id: None,
                parent_run_id: None,
                agent_id: None,
                persona_id: None,
                visibility: MemoryVisibility::Workspace,
                payload_json: Some(json!({"task": "cron lineaged task"}).to_string()),
            })
            .await
            .unwrap();

        let tool = make_tool_with_runs(vec![]).with_shared_memory(memory, "/tmp");
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("0 total"));
        assert!(result.output.contains("0 running"));
        assert!(result.output.contains("0 memory-backed recovered"));
    }
}
