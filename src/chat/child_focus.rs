//! Child input queues and commands, independent of the main conversation.
use super::binding::{ChatOperatorSpawn, ChatProviderBinding};
use crate::channels::traits::ChannelMessage;
use crate::memory::Memory;
use crate::memory::child_sessions::{ChildSessionRecord, ChildTurn};
use crate::tools::sessions_spawn::{SubAgentRun, SubAgentStatus};
use anyhow::Context;
use std::{collections::VecDeque, sync::Arc};

#[derive(Default)]
pub(super) struct ChildFocus {
    parent: Option<String>,
    message_queue: VecDeque<(String, crate::messaging::runtime::MessageInput)>,
    queue: VecDeque<(String, ChannelMessage)>,
    mailboxes: std::collections::HashMap<String, crate::messaging::runtime::SessionInbox>,
}

pub(super) struct ChildFocusContext<'a> {
    pub memory: &'a Arc<dyn Memory>,
    pub generation: &'a Arc<crate::config::ConfigGeneration>,
    pub parent: &'a str,
    pub security: &'a Arc<crate::security::SecurityPolicy>,
    pub service: &'a Arc<crate::runtime::turn_publication::TurnRuntimeService>,
    pub tools: &'a [Box<dyn crate::tools::Tool>],
    pub sessions: &'a super::sessions::ChatSessionsHandle,
    pub approvals: &'a super::sessions::PendingApprovals,
}

impl ChildFocusContext<'_> {
    async fn start_message(
        &self,
        record: ChildSessionRecord,
        input: crate::messaging::runtime::MessageInput,
    ) -> anyhow::Result<String> {
        crate::runtime::mailbox_child::MailboxChildSource::admit(self.service, record, input, None)
            .await?
            .continue_turn(self.tools)
            .await
    }
    pub(super) async fn view(
        &self,
        target: &str,
        seq: u64,
        mut lines: Vec<String>,
        scroll_offset: usize,
    ) -> anyhow::Result<super::sessions::ActiveSessionView> {
        const PROCESS_WORKER_LOG_TAIL_LINES: usize = 64;
        const PROCESS_WORKER_LOG_TAIL_BYTES: usize = 16 * 1024;

        let opt_record = self.record(target).ok();
        let mut opt_run = self.sessions.child_run(target).await;
        if opt_run.is_none()
            && let Some(record) = opt_record.as_ref()
        {
            opt_run = self.sessions.child_run(&record.session_key).await;
        }
        let opt_persisted = self.sessions.persisted_summary(target);
        if opt_record.is_none() && opt_run.is_none() && opt_persisted.is_none() {
            anyhow::bail!("child_session_unknown");
        }

        let mut turns = match (opt_record.as_ref(), self.memory.child_session_store()) {
            (Some(record), Some(store)) => store.history(record).unwrap_or_default(),
            _ => Vec::new(),
        };
        if let Some(run) = opt_run.as_ref() {
            let live = run.history.read().await;
            if live.len() > turns.len() {
                turns = live
                    .iter()
                    .filter(|turn| turn.role != "system")
                    .map(|turn| ChildTurn {
                        role: turn.role.clone(),
                        content: turn.content.clone(),
                        timestamp: turn.timestamp,
                        event_id: None,
                    })
                    .collect();
            }
        }
        if turns.is_empty() {
            if let Some(run) = opt_run.as_ref()
                && !run.task.trim().is_empty()
            {
                turns.push(ChildTurn {
                    role: "user".into(),
                    content: run.task.clone(),
                    timestamp: run.started_at,
                    event_id: None,
                });
            } else if let Some(summary) = opt_persisted.as_ref()
                && !summary.title.trim().is_empty()
            {
                turns.push(ChildTurn {
                    role: "user".into(),
                    content: summary.title.clone(),
                    timestamp: summary.created_at,
                    event_id: None,
                });
            }
        }

        let mut turns = public_child_turns(turns, !lines.is_empty());
        let has_non_user_output = !lines.is_empty() || turns.iter().any(|turn| turn.role != "user");

        // Process-worker live & terminal output fallback: isolated/hybrid process
        // workers commit final output to `SubAgentStatus` / `worker.result.created`
        // rather than parent `message.created` rows, and write live redacted progress
        // to `<config_dir>/logs/workers/<run_id>.log` while running.
        if !has_non_user_output {
            let config_dir = self
                .generation
                .effective
                .config_path
                .parent()
                .unwrap_or(self.generation.effective.workspace_dir.as_path());
            if let Some(run) = opt_run.as_ref() {
                match &run.status {
                    SubAgentStatus::Completed(output) if !output.trim().is_empty() => {
                        turns.push(ChildTurn {
                            role: "assistant".into(),
                            content: output.clone(),
                            timestamp: run.finished_at.unwrap_or_else(chrono::Utc::now),
                            event_id: None,
                        });
                    }
                    SubAgentStatus::Completed(_) => {
                        let log_tail = crate::tools::sessions_spawn::read_worker_log_tail(
                            config_dir,
                            &run.id,
                            PROCESS_WORKER_LOG_TAIL_LINES,
                            PROCESS_WORKER_LOG_TAIL_BYTES,
                        );
                        if !log_tail.is_empty() {
                            lines = log_tail;
                        }
                    }
                    SubAgentStatus::Failed(reason) => {
                        turns.push(ChildTurn {
                            role: "assistant".into(),
                            content: format!("[failed] {reason}"),
                            timestamp: run.finished_at.unwrap_or_else(chrono::Utc::now),
                            event_id: None,
                        });
                    }
                    SubAgentStatus::Cancelled(reason) => {
                        turns.push(ChildTurn {
                            role: "assistant".into(),
                            content: format!("[cancelled] {reason}"),
                            timestamp: run.finished_at.unwrap_or_else(chrono::Utc::now),
                            event_id: None,
                        });
                    }
                    SubAgentStatus::AwaitingInput { prompt } => {
                        let mut log_tail = crate::tools::sessions_spawn::read_worker_log_tail(
                            config_dir,
                            &run.id,
                            PROCESS_WORKER_LOG_TAIL_LINES,
                            PROCESS_WORKER_LOG_TAIL_BYTES,
                        );
                        log_tail.push(format!("[needs-input] {prompt}"));
                        lines = log_tail;
                    }
                    SubAgentStatus::Running => {
                        let log_tail = crate::tools::sessions_spawn::read_worker_log_tail(
                            config_dir,
                            &run.id,
                            PROCESS_WORKER_LOG_TAIL_LINES,
                            PROCESS_WORKER_LOG_TAIL_BYTES,
                        );
                        if !log_tail.is_empty() {
                            lines = log_tail;
                        } else {
                            let elapsed = super::sessions::model::format_elapsed_compact(
                                super::sessions::model::elapsed_seconds_between(run.started_at, chrono::Utc::now()),
                            );
                            let model_hint = run
                                .model_summary()
                                .or_else(|| opt_record.as_ref().map(|r| format!("{} / {}", r.provider, r.model)))
                                .unwrap_or_else(|| "worker".to_string());
                            lines = vec![format!(
                                "[process worker running \u{00B7} {model_hint} \u{00B7} elapsed {elapsed}]"
                            )];
                        }
                    }
                }
            } else if let Some(summary) = opt_persisted.as_ref()
                && !summary.summary.trim().is_empty()
            {
                turns.push(ChildTurn {
                    role: "assistant".into(),
                    content: summary.summary.clone(),
                    timestamp: summary.created_at,
                    event_id: None,
                });
            }
        }

        let kind = opt_persisted
            .as_ref()
            .map_or_else(|| "agent".to_string(), |summary| summary.kind.clone());
        let title = opt_record
            .as_ref()
            .map(|record| format!("{} / {} \u{00B7} {:?}", record.provider, record.model, record.level))
            .or_else(|| {
                opt_run
                    .as_ref()
                    .and_then(SubAgentRun::model_summary)
                    .map(|model_summary| format!("{model_summary} \u{00B7} {:?}", self.security.autonomy))
            })
            .or_else(|| opt_run.as_ref().map(|run| run.task.clone()))
            .or_else(|| opt_persisted.as_ref().map(|summary| summary.title.clone()))
            .unwrap_or_default();

        let logical_id = opt_run
            .as_ref()
            .map(|r| r.id.clone())
            .or_else(|| opt_record.as_ref().and_then(|r| r.runs.last().cloned()))
            .or_else(|| opt_persisted.as_ref().map(|s| s.id.clone()))
            .unwrap_or_else(|| target.to_string());
        let parent_session_key = opt_run
            .as_ref()
            .and_then(|r| r.parent_session_key.clone())
            .or_else(|| opt_record.as_ref().map(|r| r.parent_session.clone()))
            .or_else(|| (!self.parent.is_empty()).then(|| self.parent.to_string()));
        let agent_id = opt_run
            .as_ref()
            .and_then(SubAgentRun::agent_id)
            .or_else(|| opt_record.as_ref().map(|r| r.agent.clone()));
        let origin = opt_run
            .as_ref()
            .map(|r| {
                super::sessions::model::SessionOrigin::from_parent_run_id(r.parent_run_id.as_ref())
                    .as_str()
                    .to_string()
            })
            .or_else(|| opt_persisted.as_ref().map(|s| s.origin.clone()));

        let active_view = super::sessions::ActiveSessionView {
            seq,
            kind,
            title,
            turns,
            lines,
            truncated: false,
            scroll_offset,
        };
        active_view.set_scoped_identity(super::sessions::focus::ScopedSessionIdentity {
            logical_id,
            parent_session_key,
            agent_id,
            origin,
        });
        Ok(active_view)
    }
    pub(super) async fn restore(&self) -> anyhow::Result<()> {
        let workspace = self.generation.effective.workspace_id();
        let owner = super::chat_runtime_envelope(&workspace, self.parent).resolved_owner_id();
        let Some(store) = self.memory.child_session_store() else {
            return Ok(());
        };
        for record in store
            .sessions(&workspace, &owner)?
            .into_iter()
            .filter(|record| record.parent_session == self.parent)
        {
            let history = store.history(&record)?;
            let id = record.runs.last().cloned().context("child session has no run")?;
            let output = history
                .iter()
                .rev()
                .find(|turn| turn.role == "assistant")
                .map_or_else(String::new, |turn| turn.content.clone());
            let restored_run = SubAgentRun {
                id,
                task: history
                    .first()
                    .map_or_else(|| "Child session".into(), |turn| turn.content.clone()),
                owner_id: Some(owner.clone()),
                topic_id: None,
                source_message_event_id: None,
                started_at: record.created_at,
                finished_at: record.ended_at.or_else(|| Some(chrono::Utc::now())),
                status: SubAgentStatus::Completed(output),
                recipient: None,
                channel_name: Some("terminal".into()),
                abort_handle: None,
                process_control: None,
                task_control: None,
                history: Arc::new(tokio::sync::RwLock::new(
                    history
                        .into_iter()
                        .map(|turn| crate::tools::sessions_spawn::HistoryEntry {
                            role: turn.role,
                            content: turn.content,
                            timestamp: turn.timestamp,
                        })
                        .collect(),
                )),
                steer_tx: None,
                parent_run_id: Some(record.parent_run),
                parent_session_key: Some(record.parent_session),
                recovered_from_restart: true,
                session_scope_key: record.session_key,
                spawn_depth: 0,
                delegation: None,
                token_usage_records: Vec::new(),
                progress: crate::agent::idle::child_beat(),
                batch_id: None,
                agent_partition: None,
            };
            restored_run.set_agent_id(Some(record.agent));
            restored_run.set_model_summary(Some(format!("{} / {}", record.provider, record.model)));
            self.sessions.restore_child(restored_run).await;
        }
        Ok(())
    }
    fn record(&self, target: &str) -> anyhow::Result<ChildSessionRecord> {
        let workspace = self.generation.effective.workspace_id();
        let owner = super::chat_runtime_envelope(&workspace, self.parent).resolved_owner_id();
        self.memory
            .child_session_store()
            .context("child session storage unavailable")?
            .sessions(&workspace, &owner)?
            .into_iter()
            .find(|record| {
                record.parent_session == self.parent
                    && (record.session_key == target || record.runs.iter().any(|run| run == target))
            })
            .context("child_session_unknown")
    }

    async fn busy(&self, record: &ChildSessionRecord) -> bool {
        self.sessions.child_run(&record.session_key).await.is_some_and(|run| {
            matches!(
                run.status,
                SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. }
            )
        })
    }

    fn provider(&self, record: &ChildSessionRecord) -> anyhow::Result<Arc<dyn crate::providers::Provider>> {
        let config = &self.generation.effective;
        let (_, provider) = super::bootstrap::chat_provider_chain(
            config,
            &record.provider,
            crate::providers::selection::default_provider(config),
            &record.model,
            &crate::providers::provider_runtime_options_from_config(config),
        )?;
        Ok(Arc::from(provider))
    }

    async fn start(&self, record: ChildSessionRecord, message: ChannelMessage) -> anyhow::Result<String> {
        let task = message.content.strip_prefix("/now ").unwrap_or(&message.content);
        let provider = self.provider(&record)?;
        let binding = ChatProviderBinding::capture(self.generation, &provider, &record.provider, &record.model)?
            .context("child provider binding missing")?;
        let command = ChatOperatorSpawn::capture_child(&message, task, record, binding)?;
        let (mut args, source) = command
            .admit(
                Arc::clone(self.memory),
                self.parent,
                Arc::clone(self.security),
                Arc::clone(self.service),
            )
            .await?;
        let grant = serde_json::to_value(crate::security::policy::ApprovalGrant::for_resource_operation(
            "sessions_spawn",
            "sessions_spawn:spawn",
            "chat-operator",
            None,
        ))?;
        args.as_object_mut()
            .context("child arguments must be an object")?
            .insert(crate::security::policy::RUNTIME_APPROVAL_GRANT_ARG.into(), grant);
        self.execute_source(source, args).await
    }
    async fn execute_source(
        &self,
        source: crate::runtime::operator_spawn::ChildLaunchSource,
        args: serde_json::Value,
    ) -> anyhow::Result<String> {
        let tool = self
            .tools
            .iter()
            .find(|tool| tool.supports_name("sessions_spawn"))
            .context("child execution unavailable")?;
        let result = source.scope(tool.execute_named("sessions_spawn", args)).await?;
        anyhow::ensure!(
            result.success,
            "{}",
            result.error.as_deref().unwrap_or("child continuation failed")
        );
        Ok(result.output)
    }
}

impl ChildFocus {
    pub(super) async fn submit(
        &mut self,
        target: &str,
        message: ChannelMessage,
        ctx: &ChildFocusContext<'_>,
    ) -> anyhow::Result<Option<String>> {
        let command = message.content.split_whitespace().next().unwrap_or_default();
        let scoped = matches!(
            command,
            "/clear"
                | "/compact"
                | "/model"
                | "/tools"
                | "/mcp"
                | "/status"
                | "/cost"
                | "/export"
                | "/copy"
                | "/transcript"
                | "/rewind"
                | "/approve"
                | "/deny"
                | "/help"
                | "/level"
        );
        if command.starts_with('/') && !scoped && command != "/now" {
            return Ok(None);
        }
        anyhow::ensure!(
            super::is_local_operator_input(&message) && !message.sender_is_bot,
            "child focus requires local operator input"
        );
        let mut record = ctx.record(target)?;
        if !scoped {
            if ctx.busy(&record).await {
                if command == "/now" {
                    self.queue.push_front((record.session_key, message));
                } else {
                    self.queue.push_back((record.session_key, message));
                }
                return Ok(Some("Queued for the child session.".into()));
            }
            return ctx.start(record, message).await.map(Some);
        }
        if matches!(command, "/approve" | "/deny") {
            let run = ctx
                .sessions
                .child_run(&record.session_key)
                .await
                .context("child is not running")?;
            let decision = if command == "/approve" {
                crate::agent::turn_contracts::ApprovalDecision::Grant
            } else {
                crate::agent::turn_contracts::ApprovalDecision::Deny
            };
            return Ok(Some(
                if ctx.approvals.resolve(&run.id, decision) {
                    "Child approval resolved."
                } else {
                    "No pending child approval."
                }
                .into(),
            ));
        }
        if command == "/level" {
            return Ok(Some(format!(
                "Child level: {:?} (inherited from its parent).",
                record.level
            )));
        }
        let store = ctx.memory.child_session_store().context("child storage unavailable")?;
        let mut turns = store.history(&record)?;
        if matches!(command, "/clear" | "/compact" | "/rewind") || message.content.starts_with("/model ") {
            anyhow::ensure!(
                !ctx.busy(&record).await,
                "child_session_busy: wait for the current turn before changing context"
            );
            match command {
                "/clear" => turns.clear(),
                "/model" => {
                    let model = message.content.strip_prefix("/model ").unwrap_or_default().trim();
                    super::bootstrap::chat_model_switch(&ctx.generation.effective, &record.provider, model)?;
                    record.model = model.to_owned();
                }
                "/rewind" => {
                    let index = message
                        .content
                        .strip_prefix("/rewind")
                        .unwrap_or_default()
                        .trim()
                        .parse::<usize>()?;
                    let boundary = turns
                        .iter()
                        .enumerate()
                        .filter(|(_, turn)| turn.role == "user")
                        .nth(index.saturating_sub(1))
                        .map(|(index, _)| index)
                        .context("unknown child turn")?;
                    turns.truncate(boundary);
                }
                "/compact" => {
                    let provider = ctx.provider(&record)?;
                    let runtime = crate::messaging::runtime::MessagingRuntime::for_config(&ctx.generation.effective)?;
                    let address = runtime.address(&record.owner, &record.session_key, &record.agent);
                    let scope = runtime.resolve_scope(&address)?;
                    let mut envelope = crate::runtime::envelope::RuntimeEnvelope::sessions_spawn(
                        &record.workspace,
                        &record.session_key,
                        uuid::Uuid::new_v4().to_string(),
                    );
                    envelope.owner_id = Some(record.owner.clone());
                    envelope.owner_isolated = true;
                    // Unnamed child transcript rows carry no presentation
                    // agent id. The verified partition already confines reads.
                    envelope.agent_id = (record.agent != "main").then(|| record.agent.clone());
                    envelope.agent_partition = Some(runtime.store.partition(&scope)?);
                    let audit = crate::agent::document_ingest::DocumentIngestRuntime::from_envelope(
                        Arc::clone(ctx.memory),
                        &envelope,
                    )
                    .bound_to_newest_user_input()
                    .await?
                    .context("child compaction requires a durable transcript")?;
                    let mut history: Vec<_> = turns
                        .iter()
                        .map(|turn| {
                            crate::agent::turn_contracts::stored_turn_message(turn.role.clone(), turn.content.clone())
                        })
                        .collect();
                    let source = crate::agent::turn_history::CanonicalHistory::from_acknowledged(
                        None,
                        turns.iter().map(|turn| (turn.role.as_str(), turn.content.as_str())),
                    );
                    let mut compaction = ctx.generation.effective.agent.compaction.clone();
                    let mut built = None;
                    // Steering segments can have distinct run provenance. Keep
                    // more recent turns rather than invent an exact handoff for
                    // an ambiguous cold window. Every attempted patch still
                    // goes through the normal transcript provenance checks.
                    const MAX_CHILD_COMPACTION_BOUNDARIES: usize = 16;
                    for _ in 0..MAX_CHILD_COMPACTION_BOUNDARIES {
                        if let crate::agent::compaction::CompactionBuild::Patch(patch) =
                            crate::agent::compaction::build_configurable_compaction_patch_with_source_history(
                                &history,
                                &source,
                                provider.as_ref(),
                                &record.model,
                                &compaction,
                                Some(&audit),
                                crate::agent::compaction::MANUAL_COMPACT_TRIGGER,
                            )
                            .await?
                        {
                            built = Some(patch);
                            break;
                        }
                        if compaction.mode != crate::config::AgentCompactionMode::Switch
                            || compaction.keep_recent_messages >= history.len()
                        {
                            break;
                        }
                        compaction.keep_recent_messages = compaction.keep_recent_messages.saturating_add(1);
                    }
                    if let Some(patch) = built {
                        crate::agent::compaction::apply_compaction_patch_exact(&mut history, &patch)?;
                        turns = history
                            .into_iter()
                            .map(|message| ChildTurn {
                                role: message.role,
                                content: message.content,
                                timestamp: chrono::Utc::now(),
                                event_id: None,
                            })
                            .collect();
                    } else {
                        return Ok(Some(
                            "Child compaction unavailable: no older complete window has exact durable transcript provenance. Context retained.".into(),
                        ));
                    }
                }
                _ => {}
            }
            let count = turns.len();
            store.replace_context(&record, &turns)?;
            if let Some(run) = ctx.sessions.child_run(&record.session_key).await {
                *run.history.write().await = turns
                    .iter()
                    .map(|turn| crate::tools::sessions_spawn::HistoryEntry {
                        role: turn.role.clone(),
                        content: turn.content.clone(),
                        timestamp: turn.timestamp,
                    })
                    .collect();
            }
            return Ok(Some(format!("Child session updated: {count} context messages.")));
        }
        let mut session = super::session::ChatSession::new(&record.provider, &record.model);
        session.id = record.session_key.clone();
        session.turns = turns
            .iter()
            .map(|turn| super::session::ChatTurn {
                role: turn.role.clone(),
                content: turn.content.clone(),
                timestamp: turn.timestamp,
                tool_calls: Vec::new(),
                context_handoff: false,
                tool_evidence: None,
                event_id: None,
            })
            .collect();
        if let Some(run) = ctx.sessions.child_run(&record.session_key).await {
            session.token_usage_records = run.token_usage_records;
        }
        if command == "/transcript" {
            return Ok(Some(
                turns
                    .iter()
                    .map(|turn| format!("{}: {}", turn.role, turn.content))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ));
        }
        if command == "/tools" {
            let configured = ctx.generation.effective.agents.get(&record.agent);
            let names = ctx
                .tools
                .iter()
                .filter(|tool| !matches!(tool.name(), "sessions_spawn" | "delegate"))
                .filter(|tool| {
                    record.level == crate::security::AutonomyLevel::Full
                        || configured.is_none_or(|agent| {
                            agent.allowed_tools.is_empty()
                                || agent
                                    .allowed_tools
                                    .iter()
                                    .any(|name| name == "*" || tool.supports_name(name))
                        })
                })
                .map(|tool| tool.name())
                .collect::<Vec<_>>();
            return Ok(Some(format!("Child session tools: {}", names.join(", "))));
        }
        if command == "/copy" {
            let selected =
                super::copy_select::select_copy_content(&session, &message.content).map_err(anyhow::Error::msg)?;
            super::terminal_proto::copy_to_clipboard(&selected.content)?;
            return Ok(Some(super::copy_select::copy_success_message(&selected)));
        }
        if command == "/mcp" {
            return Ok(Some(format_child_mcp_output_in(
                &record,
                &ctx.generation.effective,
                ctx.tools,
                &message.content,
                crate::i18n::active_locale(),
            )));
        }
        if command == "/status" {
            return Ok(Some(format_child_status_output_in(
                &record,
                &ctx.generation.effective,
                &session,
                ctx.tools,
                &message.content,
                crate::i18n::active_locale(),
            )));
        }
        let context = super::commands::CommandContext {
            model_name: &record.model,
            provider_name: &record.provider,
            chat_session: &session,
            tools_registry: ctx.tools,
            mem: ctx.memory.as_ref(),
        };
        match super::commands::dispatch(&message.content, &context).await {
            super::commands::CommandResult::HandledWithOutput(output) => Ok(Some(output)),
            super::commands::CommandResult::Handled => Ok(Some(String::new())),
            _ => anyhow::bail!("unsupported child session command"),
        }
    }

    pub(super) async fn pump(&mut self, ctx: &ChildFocusContext<'_>) -> Vec<String> {
        let mut outputs = Vec::new();
        if self.parent.as_deref() != Some(ctx.parent) {
            self.queue.clear();
            self.message_queue.clear();
            self.mailboxes.clear();
            self.parent = Some(ctx.parent.into());
        }
        if ctx.generation.effective.memory.backend == "sqlite" {
            let messages = async {
                let runtime = crate::messaging::runtime::MessagingRuntime::for_config(&ctx.generation.effective)?;
                self.message_queue.retain(|(_, input)| input.verify(&runtime).is_ok());
                let workspace = ctx.generation.effective.workspace_id();
                let owner = super::chat_runtime_envelope(&workspace, ctx.parent).resolved_owner_id();
                let store = ctx.memory.child_session_store().context("child storage unavailable")?;
                for record in store
                    .sessions(&workspace, &owner)?
                    .into_iter()
                    .filter(|record| record.parent_session == ctx.parent)
                {
                    if ctx.busy(&record).await {
                        continue;
                    }
                    if !self.mailboxes.contains_key(&record.session_key) {
                        let inbox = runtime.register(runtime.address(&owner, &record.session_key, &record.agent))?;
                        self.mailboxes.insert(record.session_key.clone(), inbox);
                    }
                    let inputs = self
                        .mailboxes
                        .get_mut(&record.session_key)
                        .context("child inbox disappeared")?
                        .poll()?;
                    for input in inputs {
                        if input.auto_start() {
                            self.message_queue.push_back((record.session_key.clone(), input));
                        } else {
                            outputs.push(format!(
                                "Message recorded for {} (automatic reply chain stopped).",
                                record.session_key
                            ));
                        }
                    }
                }
                Ok::<(), anyhow::Error>(())
            }
            .await;
            if let Err(error) = messages {
                outputs.push(error.to_string());
            }
        }
        let mut message_index = 0;
        while message_index < self.message_queue.len() {
            let Some((target, _)) = self.message_queue.get(message_index) else {
                break;
            };
            let record = match ctx.record(target) {
                Ok(record) => record,
                Err(error) => {
                    self.message_queue.remove(message_index);
                    outputs.push(error.to_string());
                    continue;
                }
            };
            if ctx.busy(&record).await {
                message_index += 1;
                continue;
            }
            if let Some((_, input)) = self.message_queue.remove(message_index) {
                outputs.push(match ctx.start_message(record, input).await {
                    Ok(output) => output,
                    Err(error) => error.to_string(),
                });
            }
        }
        let mut index = 0;
        while index < self.queue.len() {
            let Some((target, _)) = self.queue.get(index) else {
                break;
            };
            let record = match ctx.record(target) {
                Ok(record) => record,
                Err(error) => {
                    self.queue.remove(index);
                    outputs.push(error.to_string());
                    continue;
                }
            };
            if ctx.busy(&record).await {
                index += 1;
                continue;
            }
            if let Some((_, message)) = self.queue.remove(index) {
                outputs.push(match ctx.start(record, message).await {
                    Ok(output) => output,
                    Err(error) => error.to_string(),
                });
            }
        }
        outputs
    }
}

/// The turns of a child view as the user reads them. The stored history is the
/// model's raw messages: a user message carries recalled records and a clock
/// line, an assistant tool call is JSON, a tool result is JSON. User turns lose
/// what PRX added. With retained run output (`has_output`) the assistant and
/// tool rows are that output and are dropped here; without it (a restored
/// child) they are rebuilt as the live rows `-> tool(args)` and `ok tool`.
fn public_child_turns(turns: Vec<ChildTurn>, has_output: bool) -> Vec<ChildTurn> {
    let mut out: Vec<ChildTurn> = Vec::new();
    let mut rows: Vec<String> = Vec::new();
    let mut names: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let flush = |out: &mut Vec<ChildTurn>, rows: &mut Vec<String>, at: chrono::DateTime<chrono::Utc>| {
        if !rows.is_empty() {
            out.push(ChildTurn {
                role: "assistant".into(),
                content: rows.join("\n"),
                timestamp: at,
                event_id: None,
            });
            rows.clear();
        }
    };
    for turn in turns {
        match turn.role.as_str() {
            "user" => {
                flush(&mut out, &mut rows, turn.timestamp);
                let text = crate::agent::context_recall::user_authored_text(&turn.content)
                    .trim()
                    .to_owned();
                if !text.is_empty() {
                    out.push(ChildTurn { content: text, ..turn });
                }
            }
            "assistant" if !has_output => {
                let value = serde_json::from_str::<serde_json::Value>(&turn.content).ok();
                let calls = value
                    .as_ref()
                    .and_then(|value| value.get("tool_calls"))
                    .and_then(serde_json::Value::as_array);
                let Some(calls) = calls else {
                    flush(&mut out, &mut rows, turn.timestamp);
                    out.push(turn);
                    continue;
                };
                if let Some(text) = value
                    .as_ref()
                    .and_then(|value| value.get("content"))
                    .and_then(serde_json::Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                {
                    flush(&mut out, &mut rows, turn.timestamp);
                    out.push(ChildTurn {
                        content: text.to_owned(),
                        ..turn.clone()
                    });
                }
                for call in calls {
                    let name = call.get("name").and_then(serde_json::Value::as_str).unwrap_or("tool");
                    if let Some(id) = call.get("id").and_then(serde_json::Value::as_str) {
                        names.insert(id.to_owned(), name.to_owned());
                    }
                    let args = call
                        .get("arguments")
                        .and_then(serde_json::Value::as_str)
                        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                        .map(|args| args.to_string())
                        .unwrap_or_default();
                    rows.push(if args.is_empty() || args == "{}" {
                        format!("\u{2192} {name}")
                    } else {
                        format!("\u{2192} {name}({args})")
                    });
                }
            }
            "tool" if !has_output => {
                let name = serde_json::from_str::<serde_json::Value>(&turn.content)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("tool_call_id")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
                    .and_then(|id| names.get(&id).cloned())
                    .unwrap_or_else(|| "tool".to_owned());
                rows.push(format!("\u{2713} {name}"));
            }
            "assistant" | "tool" => {}
            _ => {
                flush(&mut out, &mut rows, turn.timestamp);
                out.push(turn);
            }
        }
    }
    let at = out.last().map_or_else(chrono::Utc::now, |turn| turn.timestamp);
    flush(&mut out, &mut rows, at);
    out
}

fn format_child_mcp_output_in(
    record: &ChildSessionRecord,
    effective: &crate::config::Config,
    tools: &[Box<dyn crate::tools::Tool>],
    message_content: &str,
    locale: crate::i18n::LocaleId,
) -> String {
    use crate::i18n::catalog;

    let rest = message_content.trim().strip_prefix("/mcp").unwrap_or_default().trim();
    if !rest.is_empty() {
        return catalog::lookup(locale, "chat.cmd.mcp_usage");
    }
    let configured = effective.agents.get(&record.agent);
    let mcp_allowed = record.level == crate::security::AutonomyLevel::Full
        || configured.is_none_or(|agent| {
            agent.allowed_tools.is_empty() || agent.allowed_tools.iter().any(|name| name == "*" || name == "mcp_call")
        });
    if !mcp_allowed {
        return catalog::lookup_args(locale, "chat.cmd.mcp_child_disallowed", &[("agent", &record.agent)]);
    }
    let body = super::commands::mcp::format_mcp_from_tools_registry_in(tools, locale);
    let scope_note = if record.mode == "process" {
        catalog::lookup_args(locale, "chat.cmd.mcp_scope_process_worker", &[("agent", &record.agent)])
    } else {
        catalog::lookup_args(locale, "chat.cmd.mcp_scope_shared_child", &[("agent", &record.agent)])
    };
    format!("{scope_note}\n{body}")
}

fn format_child_status_output_in(
    record: &ChildSessionRecord,
    effective: &crate::config::Config,
    session: &super::session::ChatSession,
    tools: &[Box<dyn crate::tools::Tool>],
    message_content: &str,
    locale: crate::i18n::LocaleId,
) -> String {
    use crate::i18n::catalog;

    if super::commands::status::parse_status_slash_command(message_content)
        != Some(super::commands::status::StatusSlashCommand::Show)
    {
        return catalog::lookup(locale, "chat.cmd.status_usage");
    }
    let configured = effective.agents.get(&record.agent);
    let mcp_allowed = record.level == crate::security::AutonomyLevel::Full
        || configured.is_none_or(|agent| {
            agent.allowed_tools.is_empty() || agent.allowed_tools.iter().any(|name| name == "*" || name == "mcp_call")
        });
    let mcp_snapshot = if mcp_allowed {
        super::commands::mcp::snapshot_from_tools_registry_in(tools, locale)
    } else {
        super::commands::mcp::McpStatusSnapshot::Unavailable {
            reason: catalog::lookup_args(locale, "chat.cmd.mcp_child_disallowed", &[("agent", &record.agent)]),
        }
    };
    let env_disabled = super::awareness_client::is_awareness_disabled_by_env();
    let awareness_enabled = !env_disabled && effective.chat.awareness_enabled;
    let disable_reason = if env_disabled {
        Some(super::awareness_client::AwarenessDisableReason::EnvOverride)
    } else if !effective.chat.awareness_enabled {
        Some(super::awareness_client::AwarenessDisableReason::ConfigDisabled)
    } else {
        None
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let local_view = awareness_enabled.then(|| {
        super::commands::aware::local_process_awareness_snapshot(effective.workspace_id().into_owned(), now_ms)
    });
    let max_ctx = effective.agent.compaction.max_context_tokens;
    let worker_status = crate::chat::action::ProviderWorkerStatus::default();
    super::commands::status::format_chat_status_in(
        &super::commands::status::ChatStatusInput {
            chat_session: session,
            provider_name: &record.provider,
            model_name: &record.model,
            model_level: None,
            chat_mode: session.mode,
            autonomy_level: record.level,
            config: Some(effective),
            context_used_tokens: None,
            context_window_tokens: (max_ctx > 0).then_some(max_ctx),
            awareness_enabled,
            awareness_disable_reason: disable_reason,
            awareness_view: local_view.as_deref(),
            now_ms,
            sessions_entries: &[],
            queue_status: crate::chat::action::MainQueueStatus::default(),
            worker_status: &worker_status,
            mcp_snapshot: &mcp_snapshot,
        },
        locale,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::traits::ChatKind;
    use crate::config::{Config, ConfigGeneration, DelegateAgentConfig, McpConfig, McpServerConfig, McpTransport};
    use crate::i18n::LocaleId;
    use crate::memory::child_sessions::{ChildSessionContext, ChildSessionStore, ScopedChildRecord};
    use crate::memory::{MemoryCategory, MemoryEntry};
    use crate::security::{AutonomyLevel, SecurityPolicy};
    use crate::tools::{McpTool, Tool};
    use async_trait::async_trait;
    use std::collections::{BTreeMap, HashMap};

    struct StubChildMemory {
        records: Vec<ChildSessionRecord>,
    }

    impl ChildSessionStore for StubChildMemory {
        fn sessions(&self, _workspace: &str, _owner: &str) -> anyhow::Result<Vec<ChildSessionRecord>> {
            Ok(self.records.clone())
        }

        fn history(&self, _record: &ChildSessionRecord) -> anyhow::Result<Vec<ChildTurn>> {
            Ok(Vec::new())
        }

        fn partition(&self, _record: &ChildSessionRecord) -> anyhow::Result<Option<crate::memory::AgentPartition>> {
            Ok(None)
        }

        fn replace_context(&self, _record: &ChildSessionRecord, _turns: &[ChildTurn]) -> anyhow::Result<()> {
            Ok(())
        }

        fn load(&self, _key: &str, _context: &ChildSessionContext) -> anyhow::Result<Option<ScopedChildRecord>> {
            Ok(None)
        }

        fn update(
            &self,
            _key: &str,
            _context: &ChildSessionContext,
            _update: &mut dyn FnMut(Option<&str>) -> anyhow::Result<String>,
        ) -> anyhow::Result<ScopedChildRecord> {
            anyhow::bail!("stub store is read-only")
        }
    }

    #[async_trait]
    impl Memory for StubChildMemory {
        fn name(&self) -> &str {
            "stub-child"
        }

        fn child_session_store(&self) -> Option<&dyn ChildSessionStore> {
            Some(self)
        }

        async fn store(
            &self,
            _key: &str,
            _content: &str,
            _category: MemoryCategory,
            _session_id: Option<&str>,
        ) -> anyhow::Result<()> {
            Ok(())
        }

        async fn recall(
            &self,
            _query: &str,
            _limit: usize,
            _session_id: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            Ok(Vec::new())
        }

        async fn get(&self, _key: &str) -> anyhow::Result<Option<MemoryEntry>> {
            Ok(None)
        }

        async fn list(
            &self,
            _category: Option<&MemoryCategory>,
            _session_id: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            Ok(Vec::new())
        }

        async fn forget(&self, _key: &str) -> anyhow::Result<bool> {
            Ok(false)
        }

        async fn count(&self) -> anyhow::Result<usize> {
            Ok(0)
        }

        async fn increment_useful_count(&self, _id: &str) -> anyhow::Result<()> {
            Ok(())
        }

        async fn health_check(&self) -> bool {
            true
        }

        fn supports_document_ingest(&self) -> bool {
            false
        }
    }

    fn make_child_record(session_key: &str, agent: &str, mode: &str, level: AutonomyLevel) -> ChildSessionRecord {
        ChildSessionRecord {
            workspace: "ws-1".to_string(),
            owner: "owner-1".to_string(),
            session_key: session_key.to_string(),
            parent_session: "parent-1".to_string(),
            parent_run: "run-parent".to_string(),
            parent_operation_id: None,
            agent: agent.to_string(),
            mode: mode.to_string(),
            provider: "ollama".to_string(),
            model: "prx-local-model".to_string(),
            level,
            created_at: chrono::Utc::now(),
            ended_at: None,
            status: "completed".to_string(),
            runs: vec!["run-1".to_string()],
            context_after: 0,
            context: Vec::new(),
            workflow: None,
        }
    }

    fn terminal_msg(content: &str) -> ChannelMessage {
        ChannelMessage {
            id: "m1".to_string(),
            sender: "user".to_string(),
            reply_target: "user".to_string(),
            content: content.to_string(),
            channel: "terminal".to_string(),
            timestamp: 1,
            thread_ts: None,
            chat_kind: ChatKind::Dm,
            chat_title: None,
            sender_display: None,
            mentioned_uuids: Vec::new(),
            mentioned: false,
            is_group_hint: false,
            sender_is_bot: false,
        }
    }

    #[tokio::test]
    async fn child_focus_mcp_distinguishes_shared_process_and_disallowed_scopes() {
        let tmp = tempfile::tempdir().expect("test: tempdir");
        let mut config = Config::default();
        config.workspace_dir = tmp.path().to_path_buf();
        config.config_path = tmp.path().join("config.toml");
        config.default_provider = Some("ollama".to_string());
        config.default_model = Some("prx-local-model".to_string());
        let mut restricted_agent = DelegateAgentConfig::on("ollama".to_string(), "prx-local-model".to_string());
        restricted_agent.allowed_tools = vec!["file_read".to_string()];
        config.agents.insert("reader_bot".to_string(), restricted_agent);

        let mut mcp_cfg = McpConfig::default();
        mcp_cfg.servers.insert(
            "fixture".to_string(),
            McpServerConfig {
                transport: McpTransport::Stdio,
                command: None,
                args: Vec::new(),
                url: None,
                env: HashMap::new(),
                startup_timeout_ms: 10_000,
                request_timeout_ms: None,
                tool_name_prefix: "mcp".to_string(),
                allow_tools: Vec::new(),
                deny_tools: Vec::new(),
                working_dir: None,
                headers: BTreeMap::new(),
                ca_cert_path: None,
            },
        );
        let mcp_tool = McpTool::new(Arc::new(SecurityPolicy::default()), mcp_cfg, tmp.path().to_path_buf());
        mcp_tool
            .test_publish_tools("fixture", &["read_doc"])
            .expect("test: publish tools");
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(mcp_tool)];

        let shared_child = make_child_record("child-shared", "coder", "task", AutonomyLevel::Full);
        let process_child = make_child_record("child-proc", "worker_a", "process", AutonomyLevel::Full);
        let disallowed_child = make_child_record("child-restricted", "reader_bot", "task", AutonomyLevel::Supervised);
        let full_overrides_allowlist =
            make_child_record("child-full-override", "reader_bot", "task", AutonomyLevel::Full);

        // Bilingual unit checks on all scope variants (en + zh-CN)
        let en_shared = format_child_mcp_output_in(&shared_child, &config, &tools, "/mcp", LocaleId::En);
        assert!(
            en_shared.starts_with("Child session coder (shared runtime MCP cache):\n"),
            "{en_shared}"
        );
        assert!(en_shared.contains("fixture (stdio, healthy, 1 tool)"), "{en_shared}");

        let zh_shared = format_child_mcp_output_in(&shared_child, &config, &tools, "/mcp", LocaleId::ZhCn);
        let expected_zh_shared_prefix = format!(
            "{}\n",
            crate::i18n::catalog::lookup_args(LocaleId::ZhCn, "chat.cmd.mcp_scope_shared_child", &[("agent", "coder")])
        );
        assert!(zh_shared.starts_with(&expected_zh_shared_prefix), "{zh_shared}");
        let zh_healthy = crate::i18n::catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_status_healthy");
        let zh_one_tool = crate::i18n::catalog::lookup(LocaleId::ZhCn, "chat.cmd.mcp_tools_one");
        assert_ne!(zh_healthy, "healthy");
        assert!(
            zh_shared.contains(&format!("fixture (stdio, {zh_healthy}, {zh_one_tool})")),
            "{zh_shared}"
        );

        let en_proc = format_child_mcp_output_in(&process_child, &config, &tools, "/mcp", LocaleId::En);
        assert!(
            en_proc.starts_with(
                "Child session worker_a (isolated worker process; showing parent cached MCP configuration):\n"
            ),
            "{en_proc}"
        );
        assert!(en_proc.contains("fixture (stdio, healthy, 1 tool)"), "{en_proc}");

        let zh_proc = format_child_mcp_output_in(&process_child, &config, &tools, "/mcp", LocaleId::ZhCn);
        let expected_zh_proc_prefix = format!(
            "{}\n",
            crate::i18n::catalog::lookup_args(
                LocaleId::ZhCn,
                "chat.cmd.mcp_scope_process_worker",
                &[("agent", "worker_a")]
            )
        );
        assert!(zh_proc.starts_with(&expected_zh_proc_prefix), "{zh_proc}");
        assert_ne!(zh_proc, en_proc);

        let en_disallowed = format_child_mcp_output_in(&disallowed_child, &config, &tools, "/mcp", LocaleId::En);
        assert_eq!(
            en_disallowed,
            "Child session reader_bot: MCP tools are not enabled in allowed_tools."
        );
        let zh_disallowed = format_child_mcp_output_in(&disallowed_child, &config, &tools, "/mcp", LocaleId::ZhCn);
        assert_eq!(
            zh_disallowed,
            crate::i18n::catalog::lookup_args(
                LocaleId::ZhCn,
                "chat.cmd.mcp_child_disallowed",
                &[("agent", "reader_bot")]
            )
        );
        assert_ne!(zh_disallowed, en_disallowed);

        // At Full autonomy, allowed_tools never gates MCP (PRX unrestricted-by-default rule)
        let en_full_override =
            format_child_mcp_output_in(&full_overrides_allowlist, &config, &tools, "/mcp", LocaleId::En);
        assert!(
            en_full_override.contains("fixture (stdio, healthy, 1 tool)"),
            "{en_full_override}"
        );

        // End-to-end ChildFocus::submit routing check (`scoped` includes `/mcp` and `/mcp extra`)
        let memory: Arc<dyn Memory> = Arc::new(StubChildMemory {
            records: vec![shared_child, process_child, disallowed_child],
        });
        let generation = ConfigGeneration::for_child(&config).expect("test: ConfigGeneration::for_child");
        let security = Arc::new(SecurityPolicy::default());
        let service = crate::runtime::turn_publication::TurnPublication {
            security: Arc::clone(&security),
            hooks: Arc::new(crate::hooks::HookManager::new(tmp.path().to_path_buf())),
            generation: Arc::clone(&generation),
            registry: Arc::new(Vec::new()),
            mcp_tool: None,
            observer: Arc::new(crate::observability::noop::NoopObserver),
            memory: Arc::clone(&memory),
            plugin_generation: 0,
        }
        .publish(crate::tools::capability::turn_state::TurnSurfaceKind::Interactive)
        .await
        .expect("test: publish TurnRuntimeService");
        let sessions = crate::chat::sessions::ChatSessionsHandle::new(Arc::new(tokio::sync::RwLock::new(Vec::new())));
        let approvals = crate::chat::sessions::PendingApprovals::default();
        let ctx = ChildFocusContext {
            memory: &memory,
            generation: &generation,
            parent: "parent-1",
            security: &security,
            service: &service,
            tools: &tools,
            sessions: &sessions,
            approvals: &approvals,
        };

        let mut focus = ChildFocus::default();
        let submitted = focus
            .submit("child-proc", terminal_msg("/mcp"), &ctx)
            .await
            .expect("test: submit /mcp to process child")
            .expect("test: /mcp must be handled as scoped child command");
        assert!(submitted.contains("worker_a"), "{submitted}");
        assert!(submitted.contains("fixture"), "{submitted}");

        let usage = focus
            .submit("child-shared", terminal_msg("/mcp extra"), &ctx)
            .await
            .expect("test: submit /mcp extra to shared child")
            .expect("test: /mcp extra must return usage");
        assert_eq!(usage, crate::i18n::tr("chat.cmd.mcp_usage"));
    }

    #[tokio::test]
    async fn process_worker_view_renders_live_redacted_log_and_terminal_output_with_scoped_identity() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut config = Config::default();
        config.config_path = tmp.path().join("config.toml");
        config.workspace_dir = tmp.path().join("workspace");
        std::fs::create_dir_all(&config.workspace_dir).expect("create workspace");

        let log_dir = tmp.path().join("logs").join("workers");
        std::fs::create_dir_all(&log_dir).expect("create worker log dir");
        let run_id = "a92913d8-1234-4000-8000-abcdef012345";
        std::fs::write(
            log_dir.join(format!("{run_id}.log")),
            "step 1: scanning modules\nAuthorization: Bearer sk-secret-token-1234567890abcdef\nstep 2: half done\n",
        )
        .expect("write worker log");

        let run = SubAgentRun {
            agent_partition: None,
            progress: crate::agent::idle::child_beat(),
            batch_id: None,
            id: run_id.to_string(),
            task: "analyze repository layout".to_string(),
            owner_id: None,
            topic_id: None,
            source_message_event_id: None,
            started_at: chrono::Utc::now() - chrono::Duration::seconds(9),
            finished_at: None,
            status: SubAgentStatus::Running,
            recipient: None,
            channel_name: Some("terminal".to_string()),
            abort_handle: None,
            process_control: None,
            task_control: None,
            history: Arc::new(tokio::sync::RwLock::new(Vec::new())),
            steer_tx: None,
            parent_run_id: Some("turn-42".to_string()),
            parent_session_key: Some("chat:parent-a".to_string()),
            recovered_from_restart: false,
            session_scope_key: format!("worker:{run_id}"),
            spawn_depth: 1,
            delegation: None,
            token_usage_records: Vec::new(),
        };
        run.set_agent_id(Some("auditor".to_string()));
        run.set_model_summary(Some("openrouter / qwen-coder".to_string()));

        let runs = Arc::new(tokio::sync::RwLock::new(vec![run]));
        let mut sessions = crate::chat::sessions::ChatSessionsHandle::new(Arc::clone(&runs));
        sessions.set_parent_session_scope("parent-a", "chat:parent-a");

        // No ChildSessionRecord exists in StubChildMemory (typical model-spawned process worker).
        let memory: Arc<dyn Memory> = Arc::new(StubChildMemory { records: Vec::new() });
        let generation = ConfigGeneration::for_child(&config).expect("ConfigGeneration::for_child");
        let security = Arc::new(SecurityPolicy::default());
        let service = crate::runtime::turn_publication::TurnPublication {
            security: Arc::clone(&security),
            hooks: Arc::new(crate::hooks::HookManager::new(tmp.path().to_path_buf())),
            generation: Arc::clone(&generation),
            registry: Arc::new(Vec::new()),
            mcp_tool: None,
            observer: Arc::new(crate::observability::noop::NoopObserver),
            memory: Arc::clone(&memory),
            plugin_generation: 0,
        }
        .publish(crate::tools::capability::turn_state::TurnSurfaceKind::Interactive)
        .await
        .expect("publish TurnRuntimeService");
        let approvals = crate::chat::sessions::PendingApprovals::default();
        let tools: Vec<Box<dyn crate::tools::Tool>> = Vec::new();
        let ctx = ChildFocusContext {
            memory: &memory,
            generation: &generation,
            parent: "chat:parent-a",
            security: &security,
            service: &service,
            tools: &tools,
            sessions: &sessions,
            approvals: &approvals,
        };

        // 1) While Running: renders user task prompt + redacted live WorkerLog lines + scoped identity.
        let running_view = ctx
            .view(run_id, 5105, Vec::new(), 0)
            .await
            .expect("process worker view while running");
        assert_eq!(running_view.turns.len(), 1);
        assert_eq!(running_view.turns.first().map(|t| t.role.as_str()), Some("user"));
        assert_eq!(
            running_view.turns.first().map(|t| t.content.as_str()),
            Some("analyze repository layout")
        );
        let joined_lines = running_view.lines.join("\n");
        assert!(joined_lines.contains("step 1: scanning modules"), "{joined_lines}");
        assert!(joined_lines.contains("step 2: half done"), "{joined_lines}");
        assert!(
            !joined_lines.contains("sk-secret-token-1234567890abcdef"),
            "WorkerLog tail must be secret-redacted: {joined_lines}"
        );
        let identity = running_view.scoped_identity().expect("scoped identity attached");
        assert_eq!(identity.logical_id, run_id);
        assert_eq!(identity.parent_session_key.as_deref(), Some("chat:parent-a"));
        assert_eq!(identity.agent_id.as_deref(), Some("auditor"));
        assert_eq!(identity.origin.as_deref(), Some("model"));

        // 2) After Completed: renders prompt + final assistant result output cleanly.
        {
            let mut guard = runs.write().await;
            if let Some(first) = guard.first_mut() {
                first.status = SubAgentStatus::Completed("final process worker report".to_string());
                first.finished_at = Some(chrono::Utc::now());
            }
        }
        let completed_view = ctx
            .view(run_id, 5105, Vec::new(), 0)
            .await
            .expect("process worker view after completion");
        assert_eq!(completed_view.turns.len(), 2);
        assert_eq!(completed_view.turns.get(1).map(|t| t.role.as_str()), Some("assistant"));
        assert_eq!(
            completed_view.turns.get(1).map(|t| t.content.as_str()),
            Some("final process worker report")
        );
    }
}
