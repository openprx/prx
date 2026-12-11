//! sessions_send — send a steering message to a running sub-agent session.
//!
//! Exposes cross-session message injection as a dedicated tool,
//! aligning with OpenClaw's `sessions_send` capability.
//! Internally this invokes the same steer-channel mechanism as
//! the 'steer' action in sessions_spawn.

use super::sessions_spawn::{SubAgentRun, SubAgentStatus};
use super::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use crate::memory::{Memory, MemoryEventRecording, MemoryFabric, MessageEventScope};
use crate::security::policy::{ApprovalGrant, ResourceRiskLevel};
use crate::security::{SecurityPolicy, SideEffectGate};
use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;
use tokio::sync::RwLock;

/// Tool that sends a message to a running sub-agent session to redirect it.
pub struct SessionsSendTool {
    messaging: Option<Arc<crate::config::Config>>,
    mailbox: Option<Arc<dyn crate::messaging::send::MailboxSender>>,
    active_runs: Arc<RwLock<Vec<SubAgentRun>>>,
    security: Arc<SecurityPolicy>,
    memory: Option<Arc<dyn Memory>>,
    source_fabric: Option<MemoryFabric>,
    event_recording: MemoryEventRecording,
}

impl SessionsSendTool {
    pub fn new(active_runs: Arc<RwLock<Vec<SubAgentRun>>>) -> Self {
        Self::with_security(active_runs, Arc::new(SecurityPolicy::default()))
    }

    pub fn with_security(active_runs: Arc<RwLock<Vec<SubAgentRun>>>, security: Arc<SecurityPolicy>) -> Self {
        Self {
            messaging: None,
            mailbox: None,
            active_runs,
            security,
            memory: None,
            source_fabric: None,
            event_recording: MemoryEventRecording::default(),
        }
    }
    pub fn with_messaging(mut self, config: &crate::config::Config) -> Self {
        self.messaging = Some(Arc::new(config.clone()));
        self
    }

    /// Opt-in only; activation owns registration of the address-based schema.
    pub fn with_mailbox(mut self, sender: Arc<dyn crate::messaging::send::MailboxSender>) -> Self {
        self.mailbox = Some(sender);
        self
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

    async fn record_steer_event(&self, run: &SubAgentRun, message: &str) {
        let Some(fabric) = self.memory_fabric() else {
            return;
        };
        let mut scope = MessageEventScope::new("sessions_send", crate::memory::MemoryVisibility::Workspace)
            .with_session_key(run.session_scope_key.clone())
            .with_run_id(run.id.clone());
        if let Some(owner_id) = run.owner_id.as_deref() {
            scope = scope.with_owner_id(owner_id);
        }
        if let Some(parent_run_id) = run.parent_run_id.as_deref() {
            scope = scope.with_parent_run_id(parent_run_id);
        }
        let payload = json!({
            "task": run.task,
            "status": "running",
            "owner_id": run.owner_id,
            "topic_id": run.topic_id,
            "parent_task_id": run.parent_run_id,
            "source_message_event_id": run.source_message_event_id,
            "message_preview": message.chars().take(500).collect::<String>(),
            "operation": "sessions_send.steer"
        });
        if let Err(error) = fabric
            .record_task_event(scope, run.id.clone(), "task.steered", Some(payload.to_string()))
            .await
        {
            tracing::warn!(run_id = %run.id, "failed to record sessions_send task.steered event: {error}");
        }
    }
}

#[async_trait]
impl Tool for SessionsSendTool {
    fn name(&self) -> &str {
        "sessions_send"
    }

    fn description(&self) -> &str {
        if self.mailbox.is_some() || self.messaging.is_some() {
            return "Send an ordinary message using 'to' to a logical session, including an idle child. \
                Use its exact session_key (retain the spawn: prefix), or 'parent' from a child. \
                An object target is {session, instance?, owner?, agent?}; local defaults use the caller's instance/owner and main agent. \
                A remote target needs the full pinned SPIFFE instance ID and session; omit owner, which the receiver supplies through mTLS pins. \
                Use 'run_id' only to steer a currently running execution. Supply exactly one of 'to' or 'run_id', plus 'message'.";
        }
        "Send a message to a running sub-agent session to redirect or update its instructions. \
         Use this for cross-session communication: inject new context, pivot the task, \
         or provide additional information to a running sub-agent. \
         Use sessions_list to find the run_id of the target session."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        if self.mailbox.is_some() || self.messaging.is_some() {
            return json!({"type":"object","additionalProperties":false,
                "properties":{"run_id":{"type":"string","minLength":1,"description":"Live execution ID for steering only; omit when sending an ordinary message with to."},
                "to":{"description":"Exact logical session_key (including spawn:), parent alias, or address object. Remote instance is a full pinned SPIFFE ID; omit owner for remote sends; it is learned through mTLS pins.","oneOf":[crate::messaging::send::target_schema(),{"type":"string","minLength":1}]},
                "message":{"type":"string","minLength":1}},"required":["message"]});
        }
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "run_id": {
                    "type": "string",
                    "description": "The run ID of the target sub-agent session (from sessions_list or sessions_spawn output)."
                },
                "message": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The message/instruction to send to the running sub-agent."
                }
            },
            "required": ["run_id", "message"]
        })
    }

    fn execution_parameters_schema(&self) -> Option<Arc<serde_json::Value>> {
        let mut schema = self.parameters_schema();
        if let Some(object) = schema.as_object_mut() {
            object.insert("oneOf".into(), json!([{"required":["run_id"]},{"required":["to"]}]));
        }
        Some(Arc::new(schema))
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        if args.get("to").is_some() == args.get("run_id").is_some() {
            return Err(InvalidSendSelector.into());
        }
        if args.get("to").is_some() {
            if let Some(config) = &self.messaging {
                let runtime = crate::messaging::runtime::MessagingRuntime::for_config(config)?;
                return self.send_message(&runtime, &args).await;
            }
            use crate::messaging::{
                mailbox::MailboxError,
                send::{parse_target, send_result},
            };
            let sender = self.mailbox.as_ref().ok_or_else(|| {
                crate::messaging::mailbox::unauthorized(
                    crate::messaging::mailbox::UnauthorizedReason::WorkerSenderUnavailable,
                )
            })?;
            let object = args.as_object().ok_or(MailboxError::InvalidMetadata)?;
            if object.keys().any(|key| {
                !matches!(key.as_str(), "to" | "message")
                    && !crate::tools::execution::RUNTIME_ONLY_ARG_PREFIXES
                        .into_iter()
                        .any(|prefix| key.starts_with(prefix))
            }) {
                return Err(MailboxError::InvalidMetadata.into());
            }
            let value = args.get("to").ok_or(MailboxError::InvalidAddress)?;
            let target = if let Some(alias) = value.as_str() {
                crate::messaging::SessionAddr::new(&sender.source().instance, &sender.source().owner, alias, None)
            } else {
                parse_target(value, sender.source())?
            };
            let message = args
                .get("message")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or(MailboxError::InvalidMetadata)?;
            let result = sender.send(target, message.to_owned(), "text/plain".to_owned()).await;
            let success = result.is_ok();
            let error = result.as_ref().err().map(ToString::to_string);
            return Ok(ToolResult {
                success,
                output: send_result(result).to_string(),
                error,
            });
        }

        let run_id = args
            .get("run_id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Missing 'run_id' parameter"))?;

        let message = args
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Missing 'message' parameter"))?;

        let operation_name = format!("sessions_send:steer:{run_id}");
        let approval_grant = ApprovalGrant::from_runtime_args(self.name(), &args);
        if let Err(error) = SideEffectGate::new(&crate::tools::effective_autonomy::call_policy(&self.security))
            .authorize_resource_operation(
                self.name(),
                &operation_name,
                ResourceRiskLevel::Low,
                approval_grant.as_ref(),
            )
        {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(error),
            });
        }

        // The sender is cloned out and the registry guard dropped before the
        // send: the message channel is bounded, so a send can park until the
        // session drains it, and parking while holding this guard would deadlock
        // against the receiving loop's own registry writes.
        // C03 / V02-R4: the registry is shared by every origin in this process,
        // and steering another owner's run is a control action, not just a read.
        // An externally authenticated caller only reaches its own runs.
        let owner_scope = super::sessions_read_model::RunOwnerScope::from_args(&args);
        let (steer_tx, steered_run) = {
            let runs = self.active_runs.read().await;
            let Some(run) = runs
                .iter()
                .find(|r| r.id == run_id && owner_scope.admits(r.owner_id.as_deref(), r.agent_partition.as_ref()))
            else {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!("No session found with ID `{run_id}`.")),
                });
            };

            match &run.status {
                // A suspended (AwaitingInput) run still has a live message channel,
                // so an operator message is delivered the same way as for a running
                // session.
                SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. } => {
                    if let Some(ref tx) = run.steer_tx {
                        (tx.clone(), run.clone())
                    } else {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!(
                                "Session `{run_id}` is running but has no message channel available \
                                 (it may be a legacy run without steer support)."
                            )),
                        });
                    }
                }
                SubAgentStatus::Completed(_) => {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!("Session `{run_id}` already completed; cannot send message.")),
                    });
                }
                SubAgentStatus::Failed(e) => {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!("Session `{run_id}` already failed ({e}); cannot send message.")),
                    });
                }
                SubAgentStatus::Cancelled(e) => {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!(
                            "Session `{run_id}` already cancelled ({e}); cannot send message."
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
            .map_err(|_| anyhow::anyhow!("Session message channel closed unexpectedly"))?;

        self.record_steer_event(&steered_run, message).await;
        Ok(ToolResult {
            success: true,
            output: format!(
                "Message sent to session `{run_id}`. \
                 The sub-agent will incorporate it at the next opportunity."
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

struct ResolvedMailboxCaller {
    source: crate::messaging::SessionAddr,
    source_message_event_id: Option<String>,
    run_id: Option<String>,
}

impl SessionsSendTool {
    fn resolve_top_level_caller(
        runtime: &crate::messaging::runtime::MessagingRuntime,
        args: &serde_json::Value,
    ) -> anyhow::Result<ResolvedMailboxCaller> {
        let caller_missing = || {
            anyhow::Error::from(crate::messaging::mailbox::unauthorized(
                crate::messaging::mailbox::UnauthorizedReason::CallerMissing,
            ))
        };
        let trusted = args
            .get("_prx_scope_vouched")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if !trusted {
            return Err(caller_missing());
        }
        let scope = args
            .get("_prx_scope")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(caller_missing)?;
        let session_key = scope
            .get("session_key")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(caller_missing)?;
        let owner_isolated = scope
            .get("owner_isolated")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let explicit_owner_id = scope
            .get("owner_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if owner_isolated && explicit_owner_id.is_none() {
            return Err(caller_missing());
        }

        let is_local_operator = crate::tools::execution::scope_is_local_process_operator(args);
        let channel = scope.get("channel").and_then(serde_json::Value::as_str).unwrap_or("");
        let sender = scope.get("sender").and_then(serde_json::Value::as_str).unwrap_or("");
        let runtime_source = scope
            .get("runtime_source")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let is_console_session = channel == "console" && sender == "console-user";
        let is_terminal_chat = channel == "terminal" && runtime_source == "chat";
        if !(is_local_operator || is_console_session || is_terminal_chat) {
            return Err(caller_missing());
        }

        let workspace_id = scope
            .get("workspace_id")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(&runtime.workspace);
        let owner_id = match explicit_owner_id {
            Some(owner) => owner.to_string(),
            None if is_terminal_chat || session_key.starts_with("chat:terminal:") => {
                crate::chat::chat_runtime_envelope(workspace_id, session_key).resolved_owner_id()
            }
            None => {
                crate::memory::principal::OwnerPrincipal::new(
                    workspace_id.to_string(),
                    if channel.is_empty() { "chat" } else { channel },
                    if sender.is_empty() { "local-user" } else { sender },
                    session_key.to_string(),
                    vec![crate::memory::principal::Role::Anonymous],
                )
                .owner_id
            }
        };
        let agent_id = scope
            .get("serving_agent")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("main");
        let source = runtime.address(&owner_id, session_key, agent_id);
        let source_message_event_id = scope
            .get("source_message_event_id")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string);
        let run_id = scope
            .get("run_id")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string);
        Ok(ResolvedMailboxCaller {
            source,
            source_message_event_id,
            run_id,
        })
    }

    async fn send_message(
        &self,
        runtime: &Arc<crate::messaging::runtime::MessagingRuntime>,
        args: &serde_json::Value,
    ) -> anyhow::Result<ToolResult> {
        use crate::messaging::send::MailboxSender;
        anyhow::ensure!(args.get("run_id").is_none(), "exactly one of run_id and to is required");
        let resolved = if let Some(caller) = crate::tools::execution::current_child_call_context() {
            caller.verify_tool("sessions_send")?;
            let context = caller.context();
            ResolvedMailboxCaller {
                source: runtime.address(
                    &context.envelope.resolved_owner_id(),
                    &context.envelope.session_key,
                    context.envelope.agent_id.as_deref().unwrap_or("main"),
                ),
                source_message_event_id: context.envelope.source_message_event_id.clone(),
                run_id: context.envelope.run_id.clone(),
            }
        } else {
            let resolved = Self::resolve_top_level_caller(runtime, args)?;
            let approval_grant = ApprovalGrant::from_runtime_args(self.name(), args);
            if let Err(error) = SideEffectGate::new(&crate::tools::effective_autonomy::call_policy(&self.security))
                .authorize_resource_operation(
                    self.name(),
                    "sessions_send:message",
                    ResourceRiskLevel::Low,
                    approval_grant.as_ref(),
                )
            {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(error),
                });
            }
            resolved
        };
        let source = resolved.source;
        let mut target = args
            .get("to")
            .cloned()
            .ok_or(crate::messaging::mailbox::MailboxError::InvalidAddress)?;
        if let Some(alias) = target.as_str() {
            let runs = self.active_runs.read().await;
            let run = alias
                .strip_prefix('#')
                .and_then(|index| index.parse::<usize>().ok())
                .map_or_else(
                    || {
                        runs.iter().find(|run| {
                            run.owner_id.as_deref() == Some(source.owner.as_str())
                                && (run.id == alias || run.session_scope_key == alias)
                        })
                    },
                    |index| {
                        runs.iter()
                            .filter(|run| run.owner_id.as_deref() == Some(source.owner.as_str()))
                            .nth(index.checked_sub(1).unwrap_or(usize::MAX))
                    },
                );
            if let Some(run) = run {
                target = serde_json::json!({"session":run.session_scope_key,"agent":run.agent_partition.as_ref().map_or("main",|partition| match &partition.key {crate::memory::PartitionKey::Main=>"main",crate::memory::PartitionKey::Named{name,..}=>name.as_str()})});
            } else if alias.starts_with("chat-")
                && !alias.contains(':')
                && let Some((prefix, _)) = source.session.rsplit_once(':')
            {
                target = serde_json::Value::String(format!("{prefix}:{alias}"));
            }
        }
        let target = runtime.alias(&source, &target)?;
        let text = args
            .get("message")
            .and_then(serde_json::Value::as_str)
            .filter(|text| !text.is_empty())
            .ok_or(crate::messaging::mailbox::MailboxError::InvalidMetadata)?;
        let sender = runtime.bind_run(
            source,
            resolved.source_message_event_id.as_deref(),
            resolved.run_id.as_deref(),
        )?;
        let result = sender.send(target, text.into(), "text/plain".into()).await;
        Ok(ToolResult {
            success: result.is_ok(),
            error: result.as_ref().err().map(ToString::to_string),
            output: crate::messaging::send::send_result(result).to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{MemoryPrincipal, SqliteMemory};
    use crate::tools::sessions_spawn::{SubAgentRun, SubAgentStatus};
    use chrono::Utc;

    fn make_running_run(id: &str) -> (SubAgentRun, tokio::sync::mpsc::Receiver<String>) {
        let (tx, rx) = tokio::sync::mpsc::channel(crate::tools::sessions_spawn::STEER_CHANNEL_CAPACITY);
        let run = SubAgentRun {
            agent_partition: None,
            progress: crate::agent::idle::child_beat(),
            batch_id: None,
            id: id.to_string(),
            task: "some task".to_string(),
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
        (run, rx)
    }

    /// C03 / V02-R4: steering a run is a control action on the shared registry.
    /// An externally authenticated caller must not reach another owner's run,
    /// even when it names the run id exactly.
    #[tokio::test]
    async fn c03_an_owner_isolated_caller_cannot_steer_another_owners_run() {
        let (mut run_a, mut rx_a) = make_running_run("run-a");
        run_a.owner_id = Some("owner:ws:agent:issuer-a:subject".to_string());
        let (mut run_b, mut rx_b) = make_running_run("run-b");
        run_b.owner_id = Some("owner:ws:agent:issuer-b:subject".to_string());
        let tool = SessionsSendTool::new(Arc::new(RwLock::new(vec![run_a, run_b])));

        let scoped_call = |run_id: &str, message: &str| {
            json!({
                "run_id": run_id,
                "message": message,
                "_prx_scope": {
                    "owner_id": "owner:ws:agent:issuer-b:subject",
                    "owner_isolated": true,
                },
                "_prx_scope_vouched": true,
            })
        };

        let result = tool
            .execute(scoped_call("run-a", "steer issuer A"))
            .await
            .expect("test: denied send");
        assert!(!result.success, "another owner's run must not be steerable");
        assert!(rx_a.try_recv().is_err(), "nothing may reach issuer A's channel");

        let result = tool
            .execute(scoped_call("run-b", "steer my own"))
            .await
            .expect("test: allowed send");
        assert!(result.success, "the caller's own run stays steerable: {result:?}");
        assert_eq!(rx_b.try_recv().ok().as_deref(), Some("steer my own"));
    }

    /// C03 / V02-R4, fail-closed half: an owner-isolated caller with no usable
    /// owner id must not steer any registry run, its own included, rather than
    /// falling through to "every run is mine".
    #[tokio::test]
    async fn c03_an_owner_isolated_caller_without_an_owner_id_cannot_steer_any_run() {
        let (mut run_a, mut rx_a) = make_running_run("run-a");
        run_a.owner_id = Some("owner:ws:agent:issuer-a:subject".to_string());
        let (run_unowned, mut rx_unowned) = make_running_run("run-unowned");
        let tool = SessionsSendTool::new(Arc::new(RwLock::new(vec![run_a, run_unowned])));

        for (label, scope) in [
            ("absent owner id", json!({ "owner_isolated": true })),
            ("blank owner id", json!({ "owner_isolated": true, "owner_id": "   " })),
        ] {
            for run_id in ["run-a", "run-unowned"] {
                let result = tool
                    .execute(json!({
                        "run_id": run_id,
                        "message": "steer without an owner",
                        "_prx_scope": scope,
                        "_prx_scope_vouched": true,
                    }))
                    .await
                    .expect("test: scoped send");
                assert!(!result.success, "{label}: `{run_id}` must not be steerable: {result:?}");
            }
        }
        assert!(rx_a.try_recv().is_err(), "nothing may reach the owned run's channel");
        assert!(
            rx_unowned.try_recv().is_err(),
            "nothing may reach the unattributed run's channel"
        );
    }

    #[test]
    fn name_and_description() {
        let runs = Arc::new(RwLock::new(Vec::new()));
        let tool = SessionsSendTool::new(runs);
        assert_eq!(tool.name(), "sessions_send");
        assert!(!tool.description().is_empty(), "expected a non-empty value");
    }

    #[tokio::test]
    async fn missing_run_id_returns_error() {
        let runs = Arc::new(RwLock::new(Vec::new()));
        let tool = SessionsSendTool::new(runs);
        let result = tool.execute(json!({"message": "hello"})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn missing_message_returns_error() {
        let runs = Arc::new(RwLock::new(Vec::new()));
        let tool = SessionsSendTool::new(runs);
        let result = tool.execute(json!({"run_id": "abc"})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn unknown_run_id_returns_failure() {
        let runs = Arc::new(RwLock::new(Vec::new()));
        let tool = SessionsSendTool::new(runs);
        let result = tool
            .execute(json!({"run_id": "nonexistent", "message": "hello"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("No session found"));
    }

    #[tokio::test]
    async fn sends_to_running_session() {
        let (run, mut rx) = make_running_run("test-run-123");
        let runs = Arc::new(RwLock::new(vec![run]));
        let tool = SessionsSendTool::new(runs);

        let result = tool
            .execute(json!({"run_id": "test-run-123", "message": "pivot to something else"}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("test-run-123"));

        // Verify the message was actually sent
        let msg = rx.try_recv().unwrap();
        assert_eq!(msg, "pivot to something else");
    }

    #[tokio::test]
    async fn sends_to_running_session_records_task_event() {
        let tmp = tempfile::TempDir::new().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let (mut run, mut rx) = make_running_run("test-run-ledger");
        run.owner_id = Some("owner-a".to_string());
        run.topic_id = Some("topic-a".to_string());
        run.source_message_event_id = Some("msg-a".to_string());
        run.parent_run_id = Some("parent-a".to_string());
        let runs = Arc::new(RwLock::new(vec![run]));
        let tool = SessionsSendTool::with_security(
            runs,
            Arc::new(crate::security::SecurityPolicy {
                workspace_dir: tmp.path().to_path_buf(),
                ..crate::security::SecurityPolicy::default()
            }),
        )
        .with_shared_memory(memory.clone());

        let result = tool
            .execute(json!({"run_id": "test-run-ledger", "message": "pivot with ledger"}))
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
        let event = events.first().expect("task event should be recorded");
        assert_eq!(event.event_type, "task.steered");
        assert_eq!(event.subject_table, "tasks");
        assert_eq!(event.subject_id, "test-run-ledger");
        let payload = event.payload_json.as_deref().unwrap_or_default();
        assert!(payload.contains("\"operation\":\"sessions_send.steer\""));
        assert!(payload.contains("\"source_message_event_id\":\"msg-a\""));
    }

    #[tokio::test]
    async fn send_obeys_readonly_resource_gate() {
        let (run, mut rx) = make_running_run("test-run-123");
        let runs = Arc::new(RwLock::new(vec![run]));
        let tool = SessionsSendTool::with_security(
            runs,
            Arc::new(crate::security::SecurityPolicy {
                autonomy: crate::security::policy::AutonomyLevel::ReadOnly,
                ..crate::security::SecurityPolicy::default()
            }),
        );

        let result = tool
            .execute(json!({"run_id": "test-run-123", "message": "pivot"}))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(result.error.unwrap_or_default().contains("read-only mode"));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn completed_session_returns_failure() {
        let run = SubAgentRun {
            agent_partition: None,
            progress: crate::agent::idle::child_beat(),
            batch_id: None,
            id: "done-run".to_string(),
            task: "finished task".to_string(),
            owner_id: None,
            topic_id: None,
            source_message_event_id: None,
            started_at: Utc::now(),
            finished_at: None,
            status: SubAgentStatus::Completed("result".to_string()),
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
        };
        let runs = Arc::new(RwLock::new(vec![run]));
        let tool = SessionsSendTool::new(runs);
        let result = tool
            .execute(json!({"run_id": "done-run", "message": "too late"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("already completed"));
    }

    #[tokio::test]
    async fn top_level_sessions_send_delivers_between_chat_sessions_and_rejects_untrusted_callers() {
        let tmp = tempfile::TempDir::new().expect("test: tempdir");
        let mut config = crate::config::Config::default();
        config.workspace_dir = tmp.path().to_path_buf();
        config.config_path = tmp.path().join("config.toml");
        config.memory.backend = "sqlite".to_string();

        let session_a_key = crate::runtime::envelope::RuntimeEnvelope::chat_canonical_session_key("chat-alpha");
        let session_b_key = crate::runtime::envelope::RuntimeEnvelope::chat_canonical_session_key("chat-beta");

        let runtime =
            crate::messaging::runtime::MessagingRuntime::for_config(&config).expect("test: messaging runtime");
        let owner = crate::chat::chat_runtime_envelope(&runtime.workspace, &session_b_key).resolved_owner_id();
        runtime
            .store
            .pin_terminal_epoch(&runtime.workspace, &owner, &session_a_key)
            .expect("test: pin session A");
        runtime
            .store
            .pin_terminal_epoch(&runtime.workspace, &owner, &session_b_key)
            .expect("test: pin session B");

        let mut inbox_b = runtime
            .register(runtime.address(&owner, &session_b_key, "main"))
            .expect("test: register inbox B");
        // Drain initial startup notification if any.
        let _ = inbox_b.take_notification();
        assert!(!inbox_b.has_unread(), "fresh inbox must start without unread messages");

        let tool = SessionsSendTool::with_security(
            Arc::new(RwLock::new(Vec::new())),
            Arc::new(crate::security::SecurityPolicy {
                workspace_dir: tmp.path().to_path_buf(),
                ..crate::security::SecurityPolicy::default()
            }),
        )
        .with_messaging(&config);

        // 1) Unscoped / untrusted caller must still fail CallerMissing!
        let untrusted = tool
            .execute(json!({
                "to": "chat-beta",
                "message": "forged without runtime scope"
            }))
            .await;
        assert!(
            untrusted.is_err(),
            "untrusted top-level sessions_send(to=...) must fail closed"
        );

        // 2) Trusted remote channel caller (e.g. Telegram) without child context must also fail closed!
        let remote_surface = tool
            .execute(json!({
                "to": "chat-beta",
                "message": "from untrusted channel",
                "_prx_scope": {
                    "sender": "remote-user",
                    "channel": "telegram",
                    "chat_type": "private",
                    "chat_id": "12345",
                    "workspace_id": runtime.workspace,
                    "session_key": "chat:telegram:12345",
                    "runtime_source": "channel"
                },
                "_prx_scope_vouched": true,
                "_prx_scope_trusted": false
            }))
            .await;
        assert!(
            remote_surface.is_err(),
            "non-operator channel surface without child context must fail closed"
        );

        // 3) Trusted top-level `prx chat` turn succeeds and marks SQLite unread for session B!
        let sent = tool
            .execute(json!({
                "to": "chat-beta",
                "message": "handoff from controller alpha",
                "_prx_scope": {
                    "sender": "user",
                    "channel": "terminal",
                    "chat_type": "private",
                    "chat_id": "terminal:user",
                    "workspace_id": runtime.workspace,
                    "session_key": session_a_key,
                    "runtime_source": "chat",
                    "owner_id": owner
                },
                "_prx_scope_vouched": true,
                "_prx_scope_trusted": true
            }))
            .await
            .expect("test: trusted top-level chat sessions_send succeeds");
        assert!(sent.success, "expected top-level sessions_send success, got {sent:?}");
        assert!(
            inbox_b.has_unread(),
            "SQLite unread probe must detect pending cross-controller message even without daemon"
        );

        let delivered = inbox_b.poll().expect("test: poll inbox B");
        assert_eq!(delivered.len(), 1);
        assert_eq!(
            delivered.first().map(|item| item.text.as_str()),
            Some(format!("[message from {session_a_key}/main]\nhandoff from controller alpha").as_str())
        );
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid_arguments: exactly one of run_id and to is required")]
struct InvalidSendSelector;
