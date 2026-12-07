use super::{
    AnnounceOrigin, DEFAULT_HISTORY_LAST_N, KILLED_BY_USER_REASON, OutboundNotice, ProcessFinalization,
    ProcessTerminationRequestResult, SessionsSpawnTool, SubAgentRun, SubAgentStatus, TaskFinalization,
    deliver_or_withhold_notice, kill_finished_run, status_label,
};
use crate::memory::{MemoryFabric, MessageEventScope};
use crate::security::SideEffectGate;
use crate::security::policy::{ApprovalGrant, ResourceRiskLevel};
use crate::tools::sessions_list::format_run_usage;
use crate::tools::sessions_read_model;
use crate::tools::traits::{Tool, ToolResult};
use chrono::Utc;
use serde_json::json;

impl SessionsSpawnTool {
    pub(super) fn memory_fabric(&self) -> Option<MemoryFabric> {
        let memory_view = crate::memory::active_view::select_optional(&self.memory);
        self.source_fabric.clone().or_else(|| {
            memory_view.as_ref().map(|memory| {
                let workspace_id = if self.security.workspace_id.is_empty() {
                    self.workspace_dir.to_string_lossy()
                } else {
                    std::borrow::Cow::Borrowed(self.security.workspace_id.as_str())
                };
                MemoryFabric::new(memory.clone(), workspace_id).with_event_recording(self.event_recording)
            })
        })
    }

    async fn record_active_run_task_event(&self, run: &SubAgentRun, event_type: &str, payload: serde_json::Value) {
        let Some(fabric) = self.memory_fabric() else {
            return;
        };
        let mut scope = MessageEventScope::new("sessions_spawn", crate::memory::MemoryVisibility::Workspace)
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
            "detail": payload
        });
        if let Err(error) = fabric
            .record_task_event(scope, run.id.clone(), event_type.to_string(), Some(payload.to_string()))
            .await
        {
            tracing::warn!(run_id = %run.id, event_type, "failed to record sessions_spawn task event: {error}");
        }
    }

    /// List all tracked sub-agent runs.
    pub(super) async fn execute_list(
        &self,
        owner_scope: &sessions_read_model::RunOwnerScope,
    ) -> anyhow::Result<ToolResult> {
        let registry = self.active_runs.read().await;
        let runs = registry
            .iter()
            .filter(|run| owner_scope.admits(run.owner_id.as_deref(), run.agent_partition.as_ref()))
            .collect::<Vec<_>>();
        if runs.is_empty() {
            return Ok(ToolResult {
                success: true,
                output: "No sub-agent runs tracked.".into(),
                error: None,
            });
        }

        let lines: Vec<String> = runs
            .iter()
            .map(|r| {
                let status = match &r.status {
                    SubAgentStatus::Running => "🔄 running".to_string(),
                    SubAgentStatus::AwaitingInput { prompt } => {
                        format!("❓ awaiting approval: {prompt}")
                    }
                    SubAgentStatus::Completed(msg) => {
                        let preview = msg.chars().take(60).collect::<String>();
                        let ellipsis = if msg.len() > 60 { "…" } else { "" };
                        format!("✅ completed: {preview}{ellipsis}")
                    }
                    SubAgentStatus::Failed(e) => format!("❌ failed: {}", super::failure::llm_visible_error(e)),
                    SubAgentStatus::Cancelled(e) => format!("⏹ cancelled: {e}"),
                };
                let age = (Utc::now() - r.started_at).num_seconds();
                let parent = r.parent_run_id.as_deref().unwrap_or("root");
                let usage = format_run_usage(&r.token_usage_records);
                let delegation = r.delegation.as_ref().map_or_else(
                    || "none recorded".to_owned(),
                    |grant| format!("requested={}, remaining_depth={}, provider={}, model={}, max_cost_cents={}",
                        grant.requested, grant.remaining_depth, grant.provider, grant.model, grant.max_cost_cents),
                );
                format!(
                    "• `{}` [source=runtime, manageable=true, usage={usage}, {age}s ago] {status}\n  task: {}\n  depth: {} | parent: {} | delegation: {delegation}",
                    r.id, r.task, r.spawn_depth, parent
                )
            })
            .collect();

        Ok(ToolResult {
            success: true,
            output: format!("Sub-agent runs ({} total):\n\n{}", runs.len(), lines.join("\n\n")),
            error: None,
        })
    }

    /// Kill a running sub-agent by its run ID.
    pub(super) async fn execute_kill(
        &self,
        run_id: &str,
        approval_grant: Option<&ApprovalGrant>,
        notice_origin: Option<&AnnounceOrigin>,
        owner_scope: &sessions_read_model::RunOwnerScope,
        args: &serde_json::Value,
    ) -> anyhow::Result<ToolResult> {
        let (process_control, task_kill_target) = {
            let mut runs = self.active_runs.write().await;
            match runs
                .iter_mut()
                .find(|r| r.id == run_id && owner_scope.admits(r.owner_id.as_deref(), r.agent_partition.as_ref()))
            {
                Some(run) => {
                    match &run.status {
                        // A live run (executing) or one suspended awaiting approval
                        // (NeedsInput) is killable: aborting the task tears down the
                        // suspended approval resolver's pending await along with it.
                        SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. } => {
                            let operation_name = format!("sessions_spawn:kill:{run_id}");
                            if let Err(error) =
                                SideEffectGate::new(&crate::tools::effective_autonomy::call_policy(&self.security))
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
                                (Some(control), None)
                            } else {
                                let recipient = run.recipient.clone();
                                // Per-turn channel bound at spawn time — kill-notify routes
                                // to the same channel + recipient as the launching message,
                                // not the shared active channel (avoids cross-channel leak).
                                let channel_name = run.channel_name.clone();
                                let rid = run.id.clone();
                                (None, Some((recipient, channel_name, rid, run.clone())))
                            }
                        }
                        // A finished run may have left background jobs running
                        // (`nohup ... &`): the kill ends those it recorded.
                        SubAgentStatus::Completed(_) => {
                            let control = run.process_control.clone();
                            drop(runs);
                            let fallback = ToolResult {
                                success: false,
                                output: String::new(),
                                error: Some(format!("Run `{run_id}` had already finished; nothing was running.")),
                            };
                            return Ok(kill_finished_run(control, &format!("Run `{run_id}`"), fallback).await);
                        }
                        SubAgentStatus::Failed(e) | SubAgentStatus::Cancelled(e) => {
                            let fallback = if run
                                .task_control
                                .as_ref()
                                .is_some_and(|control| control.finalization() == Some(TaskFinalization::Terminated))
                                || run.process_control.as_ref().is_some_and(|control| {
                                    control.finalization() == Some(ProcessFinalization::Terminated)
                                }) {
                                ToolResult {
                                    success: true,
                                    output: format!("Sub-agent `{run_id}` has been killed."),
                                    error: None,
                                }
                            } else {
                                ToolResult {
                                    success: false,
                                    output: String::new(),
                                    error: Some(format!(
                                        "Run `{run_id}` already {}: {e}; nothing was running.",
                                        status_label(&run.status)
                                    )),
                                }
                            };
                            let control = run.process_control.clone();
                            drop(runs);
                            return Ok(kill_finished_run(control, &format!("Run `{run_id}`"), fallback).await);
                        }
                    }
                }
                None => (None, None),
            }
        };

        if let Some(control) = process_control {
            return match control.request_termination(KILLED_BY_USER_REASON).await {
                ProcessTerminationRequestResult::Finalized(ProcessFinalization::Terminated) => Ok(ToolResult {
                    success: true,
                    output: format!("Sub-agent `{run_id}` has been killed."),
                    error: None,
                }),
                ProcessTerminationRequestResult::Finalized(ProcessFinalization::Natural) => Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!("Run `{run_id}` finalized before the termination request won.")),
                }),
                ProcessTerminationRequestResult::Finalized(ProcessFinalization::TerminationFailed) => Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!("Run `{run_id}` could not be terminated by its process owner.")),
                }),
                ProcessTerminationRequestResult::Finalized(ProcessFinalization::Unconfirmed) => Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!("Run `{run_id}` cleanup and settlement remain unconfirmed.")),
                }),
                ProcessTerminationRequestResult::Pending => Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!(
                        "Termination was requested for run `{run_id}`, but its process owner is still pending reap; the run remains active."
                    )),
                }),
            };
        }

        let Some((recipient_opt, channel_name_opt, rid, killed_run)) = task_kill_target else {
            return Ok(self.no_runtime_run_result(run_id, args).await);
        };

        let Some(control) = killed_run.task_control.as_ref() else {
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
                    error: Some(format!("Run `{run_id}` finalized before termination was confirmed.")),
                });
            }
            Some(TaskFinalization::Unconfirmed) | None => {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!(
                        "Termination for run `{run_id}` remains unconfirmed; cleanup has not been acknowledged."
                    )),
                });
            }
        }
        let killed_run = self
            .active_runs
            .read()
            .await
            .iter()
            .find(|run| run.id == rid)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("terminated task row is unavailable"))?;

        self.record_active_run_task_event(&killed_run, "task.killed", json!({"reason": "killed by user"}))
            .await;

        if let Some(target) = recipient_opt {
            let channel = self.resolve_announce_channel(channel_name_opt.as_deref()).await;
            // The receipt is addressed to the run's `recipient`, which the model
            // wrote on the *spawn* call — the identical bypass surface the
            // completion announcement had, and the one it kept after that was
            // closed: name any address, kill the run, and the notice went out
            // with no authorization at all.
            //
            // This does not re-open the deliberate call that a kill receipt
            // ignores `announce`. That switch answers "does a run report itself?"
            // and a kill is the operator's own action, not the run's; the ACL
            // answers "may this process address that recipient?". Two questions,
            // two mechanisms — folding them into one switch would mean either
            // silencing operator receipts or leaving them unauthorized.
            //
            // MUTATION GUARD: send directly on `channel` here instead and
            // `a_kill_notice_to_a_denied_recipient_is_withheld_and_recorded_on_the_run`
            // plus
            // `a_model_supplied_recipient_cannot_bypass_send_deny_through_the_kill_notice`
            // go red.
            deliver_or_withhold_notice(
                self.security.as_ref(),
                notice_origin,
                channel.as_ref(),
                &killed_run.history,
                &rid,
                &target,
                &format!("🤖 Sub-agent `{rid}` was killed by user."),
                OutboundNotice::KillNotice,
                None,
            )
            .await;
        } else {
            tracing::warn!(
                run_id = %rid,
                "Sub-agent was killed but no recipient configured for announcement"
            );
        }

        Ok(ToolResult {
            success: true,
            output: format!("Sub-agent `{run_id}` has been killed."),
            error: None,
        })
    }

    /// Return the conversation history of a sub-agent run.
    pub(super) async fn execute_history(
        &self,
        run_id: &str,
        last_n: Option<usize>,
        max_chars_per_entry: usize,
        owner_scope: &sessions_read_model::RunOwnerScope,
        args: &serde_json::Value,
    ) -> anyhow::Result<ToolResult> {
        if args.get("transcript").and_then(serde_json::Value::as_bool) == Some(true) {
            return self
                .execute_transcript_history(run_id, last_n, max_chars_per_entry)
                .await;
        }
        let runs = self.active_runs.read().await;
        let Some(run) = runs
            .iter()
            .find(|r| r.id == run_id && owner_scope.admits(r.owner_id.as_deref(), r.agent_partition.as_ref()))
        else {
            return Ok(self.no_runtime_run_result(run_id, args).await);
        };

        let entries = run.history.read().await;
        let usage = format_run_usage(&run.token_usage_records);
        if entries.is_empty() {
            // A process-mode run keeps no in-process transcript: once it has ended,
            // fall back to durable history under the caller's exact scope and partition.
            let terminal = matches!(
                run.status,
                SubAgentStatus::Completed(_) | SubAgentStatus::Failed(_) | SubAgentStatus::Cancelled(_)
            );
            if terminal && let Some(fabric) = self.memory_fabric() {
                drop(entries);
                drop(runs);
                let memory = fabric.memory();
                let limit = last_n.unwrap_or(DEFAULT_HISTORY_LAST_N);
                if let Some(history) =
                    sessions_read_model::recover_run_history(Some(&memory), fabric.workspace_id(), args, run_id, limit)
                        .await?
                {
                    return Ok(ToolResult {
                        success: true,
                        output: format_recovered_spawn_history(run_id, &history, max_chars_per_entry, &usage),
                        error: None,
                    });
                }
                return Ok(ToolResult {
                    success: true,
                    output: format!(
                        "No history entries for run `{run_id}` (ended; no durable history was found).\nmetadata: source=runtime, manageable=true, usage={usage}"
                    ),
                    error: None,
                });
            }
            let status = match &run.status {
                SubAgentStatus::Running => "still running, no history captured yet",
                SubAgentStatus::AwaitingInput { .. } => "awaiting approval, no history captured yet",
                SubAgentStatus::Completed(_) => "completed but history is empty",
                SubAgentStatus::Failed(_) => "failed, history may be incomplete",
                SubAgentStatus::Cancelled(_) => "cancelled, history may be incomplete",
            };
            return Ok(ToolResult {
                success: true,
                output: format!(
                    "No history entries for run `{run_id}` ({status}).\nmetadata: source=runtime, manageable=true, usage={usage}"
                ),
                error: None,
            });
        }

        let retained = last_n.unwrap_or(DEFAULT_HISTORY_LAST_N).min(entries.len());
        let skipped = entries.len().saturating_sub(retained);
        let lines: Vec<String> = entries
            .iter()
            .skip(skipped)
            .map(|e| {
                let ts = e.timestamp.format("%H:%M:%S").to_string();
                let preview: String = e.content.chars().take(max_chars_per_entry).collect();
                let ellipsis = if e.content.chars().count() > max_chars_per_entry {
                    "\n[entry truncated]"
                } else {
                    ""
                };
                format!("[{ts}] **{}**: {}{}", e.role, preview, ellipsis)
            })
            .collect();
        let omitted = if skipped > 0 {
            format!("\n\n[history omitted: {skipped} older entries; use last_n/max_chars_per_entry to adjust]")
        } else {
            String::new()
        };

        Ok(ToolResult {
            success: true,
            output: format!(
                "Conversation history for sub-agent `{run_id}` ({} entries, showing last {retained}):\nmetadata: source=runtime, manageable=true, usage={usage}\n\n{}{}",
                entries.len(),
                lines.join("\n\n"),
                omitted
            ),
            error: None,
        })
    }

    /// The stored turns of a child session, read from the child-session store.
    /// Available after a restart and for finished runs. The caller's owner is
    /// the only boundary; the parent-session match of `continue` is not applied.
    async fn execute_transcript_history(
        &self,
        run_id: &str,
        last_n: Option<usize>,
        max_chars_per_entry: usize,
    ) -> anyhow::Result<ToolResult> {
        let fabric = self
            .memory_fabric()
            .ok_or_else(|| anyhow::anyhow!("child transcripts require durable storage"))?;
        let (owner, _parent) = super::continuation::caller_owner_and_parent()?;
        let memory = fabric.memory();
        let store = memory
            .child_session_store()
            .ok_or_else(|| anyhow::anyhow!("child session storage unsupported"))?;
        let Some(record) = store
            .sessions(fabric.workspace_id(), &owner)?
            .into_iter()
            .find(|record| record.session_key == run_id || record.runs.iter().any(|run| run == run_id))
        else {
            return Ok(ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("no stored child session for run `{run_id}`")),
            });
        };
        let turns = store.history(&record)?;
        let retained = last_n.unwrap_or(DEFAULT_HISTORY_LAST_N).min(turns.len());
        let skipped = turns.len().saturating_sub(retained);
        let window: Vec<&crate::memory::child_sessions::ChildTurn> = turns.iter().skip(skipped).collect();
        // The child's own partition, so its tool rows are read with the rows
        // its turns were written under; the turns are expanded by event id.
        // A partition that cannot be built leaves the turns without tool rows;
        // the read itself does not fail and is not widened to other partitions.
        let partition = store.partition(&record);
        let principal = crate::memory::MemoryPrincipal {
            workspace_id: record.workspace.clone(),
            owner_id: Some(record.owner.clone()),
            session_key: Some(record.session_key.clone()),
            agent_partition: partition.as_ref().ok().cloned().flatten(),
            ..crate::memory::MemoryPrincipal::default()
        };
        let conversation: Vec<crate::memory::ConversationTurn> = window
            .iter()
            .enumerate()
            .map(|(index, turn)| crate::memory::ConversationTurn {
                id: i64::try_from(index).unwrap_or(i64::MAX),
                session_key: record.session_key.clone(),
                role: turn.role.clone(),
                content: turn.content.clone(),
                timestamp: turn.timestamp.to_rfc3339(),
                message_id: turn.event_id.clone(),
                message_event_id: turn.event_id.clone(),
            })
            .collect();
        let (history, window_full) = if partition.is_ok() {
            crate::context::transcript::Transcript::new(memory.as_ref(), principal)
                .expand_child_turns_noted(conversation)
                .await
        } else {
            (
                crate::context::transcript::Transcript::expand_turns_plain(conversation),
                false,
            )
        };
        let stamps: std::collections::HashMap<&str, String> = window
            .iter()
            .filter_map(|turn| {
                turn.event_id
                    .as_deref()
                    .map(|id| (id, turn.timestamp.format("%H:%M:%S").to_string()))
            })
            .collect();
        let lines: Vec<String> = history
            .messages
            .iter()
            .zip(history.event_ids.iter())
            .map(|(message, event_id)| {
                let stamp = event_id.as_deref().and_then(|id| stamps.get(id)).map(String::as_str);
                render_history_message(message, stamp, max_chars_per_entry)
            })
            .collect();
        let tool_rows_note = if partition.is_err() {
            "\n\n[tool rows unavailable: the child's agent partition could not be read]"
        } else if window_full {
            "\n\n[older tool rows may not be shown: the read window of 500 rows is full]"
        } else {
            ""
        };
        let omitted = if skipped > 0 {
            format!("\n\n[history omitted: {skipped} older entries; use last_n/max_chars_per_entry to adjust]")
        } else {
            String::new()
        };
        Ok(ToolResult {
            success: true,
            output: format!(
                "Stored transcript of child session `{}` ({} turns, showing last {retained}):\n\n{}{}{}",
                record.session_key,
                turns.len(),
                lines.join("\n\n"),
                omitted,
                tool_rows_note
            ),
            error: None,
        })
    }

    async fn no_runtime_run_result(&self, run_id: &str, args: &serde_json::Value) -> ToolResult {
        if self.recovered_run_exists(run_id, args).await {
            return ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!(
                    "Run `{run_id}` exists only as a memory-backed projected session (source=memory, manageable=false). It is not present in the current runtime registry, so sessions_spawn cannot kill, steer, or read live history for it. Use sessions_list to inspect it; treat it as stale/interrupted unless a new runtime process reattaches it."
                )),
            };
        }
        ToolResult {
            success: false,
            output: String::new(),
            error: Some(format!("No runtime run found with ID `{run_id}`.")),
        }
    }

    /// Whether the caller could recover `run_id` from memory. Asked with the
    /// caller's own scope, so another owner's recorded run is not confirmed to
    /// exist.
    async fn recovered_run_exists(&self, run_id: &str, args: &serde_json::Value) -> bool {
        let Some(fabric) = self.memory_fabric() else {
            return false;
        };
        sessions_read_model::recover_task_runs(Some(&fabric.memory()), fabric.workspace_id(), args, 100)
            .await
            .is_ok_and(|runs| runs.iter().any(|run| run.run_id == run_id))
    }

    /// Inject a steering message into a running sub-agent.
    pub(super) async fn execute_steer(
        &self,
        run_id: &str,
        message: &str,
        approval_grant: Option<&ApprovalGrant>,
        owner_scope: &sessions_read_model::RunOwnerScope,
    ) -> anyhow::Result<ToolResult> {
        // The steer sender is cloned out of the registry and the guard is
        // dropped *before* the send. The channel is bounded, so a send can now
        // park until the sub-agent drains it; parking while still holding a
        // read guard would deadlock, because the receiving loop takes a write
        // guard (`restore_running`) as its very next step after `recv`.
        let (steer_tx, run_snapshot) = {
            let runs = self.active_runs.read().await;
            let Some(run) = runs
                .iter()
                .find(|r| r.id == run_id && owner_scope.admits(r.owner_id.as_deref(), r.agent_partition.as_ref()))
            else {
                return Ok(ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!("No run found with ID `{run_id}`.")),
                });
            };

            match &run.status {
                // A suspended (AwaitingInput) run still owns a live steer channel;
                // a plain steer cancels the inner loop (tearing down the pending
                // approval await) and re-injects the operator's message as a new
                // turn, exactly as for a running session. Structured approval
                // decisions go through `/approve` / `/deny` instead.
                SubAgentStatus::Running | SubAgentStatus::AwaitingInput { .. } => {
                    let Some(ref tx) = run.steer_tx else {
                        return Ok(ToolResult {
                            success: false,
                            output: String::new(),
                            error: Some(format!(
                                "Run `{run_id}` is running but has no steer channel (legacy run)."
                            )),
                        });
                    };
                    let operation_name = format!("sessions_spawn:steer:{run_id}");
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
                }
                SubAgentStatus::Completed(_) => {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!("Run `{run_id}` already completed; cannot steer.")),
                    });
                }
                SubAgentStatus::Failed(e) | SubAgentStatus::Cancelled(e) => {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some(format!(
                            "Run `{run_id}` already {} ({e}); cannot steer.",
                            status_label(&run.status)
                        )),
                    });
                }
            }
        };

        // Backpressure, not loss: if the sub-agent has not drained its queue,
        // this await slows the steering caller down instead of growing the
        // queue without bound. `send` only fails once the receiver is gone.
        steer_tx
            .send(message.to_string())
            .await
            .map_err(|_| anyhow::anyhow!("Sub-agent steer channel closed unexpectedly"))?;

        self.record_active_run_task_event(
            &run_snapshot,
            "task.steered",
            json!({"message_preview": message.chars().take(500).collect::<String>()}),
        )
        .await;
        Ok(ToolResult {
            success: true,
            output: format!(
                "Steering message sent to sub-agent `{run_id}`. \
                 The agent will incorporate it at the next opportunity."
            ),
            error: None,
        })
    }
}

/// Queue depth for a sub-agent's steering channel.
///
/// This is a backpressure valve, not a rate limit: it is sized so that no
/// realistic operator or model ever reaches it, because a steering message is
/// an explicit, deliberate redirection of a running agent — a session with a
/// thousand of them pending has a runaway producer, not a busy one. When the
/// queue does fill, `sessions_spawn:steer` parks on `send().await` so the
/// producer is slowed rather than having messages dropped or the process
/// growing without bound. Each queued entry is one operator string, so the
/// worst-case memory held here is negligible next to the run's own history.
pub(crate) const STEER_CHANNEL_CAPACITY: usize = 1024;

/// Render a steer message as the user turn that gets injected into a sub-agent's
/// conversation.
///
/// Shared by both modes on purpose: task mode injects it in-process and process
/// mode injects it inside the worker, so a steered run reads identically in
/// `sessions_history` whichever way it was spawned.
pub(crate) fn steering_instruction(message: &str) -> String {
    format!("[Steering instruction from operator] {message}")
}

/// One history message as the transcript read shows it: a turn with its
/// time, a tool call of an assistant envelope, or a tool result. Tool text is
/// the redacted form (stored rows are redacted; it is redacted again here),
/// cut to `max_chars` with a marker.
fn render_history_message(message: &crate::providers::ChatMessage, stamp: Option<&str>, max_chars: usize) -> String {
    let parsed: Option<serde_json::Value> = serde_json::from_str(&message.content).ok();
    match (message.role.as_str(), parsed.as_ref()) {
        ("tool", Some(value)) => {
            let text = value.get("content").and_then(serde_json::Value::as_str);
            format!(
                "**tool result**: {}",
                bounded_display(text.unwrap_or(&message.content), max_chars)
            )
        }
        ("assistant", Some(value)) if value.get("tool_calls").is_some_and(serde_json::Value::is_array) => {
            let mut parts: Vec<String> = Vec::new();
            if let Some(text) = value.get("content").and_then(serde_json::Value::as_str)
                && !text.trim().is_empty()
            {
                parts.push(format!("**assistant**: {}", bounded_display(text, max_chars)));
            }
            for call in value
                .get("tool_calls")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
            {
                let name = call.get("name").and_then(serde_json::Value::as_str).unwrap_or("tool");
                let arguments = call
                    .get("arguments")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("{}");
                parts.push(format!(
                    "**tool call** `{name}`: {}",
                    bounded_display(arguments, max_chars)
                ));
            }
            parts.join("\n\n")
        }
        (role, _) => {
            let body = bounded_display(&message.content, max_chars);
            stamp.map_or_else(
                || format!("**{role}**: {body}"),
                |ts| format!("[{ts}] **{role}**: {body}"),
            )
        }
    }
}

/// Redact, then cut to `max_chars` characters, marking the cut.
fn bounded_display(text: &str, max_chars: usize) -> String {
    let redacted = crate::security::redaction::redact_secrets(text);
    if redacted.chars().count() > max_chars {
        let preview: String = redacted.chars().take(max_chars).collect();
        format!("{preview}\n[entry truncated]")
    } else {
        redacted
    }
}

fn format_recovered_spawn_history(
    run_id: &str,
    history: &sessions_read_model::RecoveredRunHistory,
    max_chars_per_entry: usize,
    usage: &str,
) -> String {
    if !history.messages.is_empty() {
        let total = history.messages.len();
        let lines: Vec<String> = history
            .messages
            .iter()
            .map(|event| {
                let body = bounded_display(&event.content, max_chars_per_entry);
                format!("[{}] **{}** {}: {}", event.created_at, event.role, event.source, body)
            })
            .collect();
        return format!(
            "Recovered conversation history for sub-agent `{run_id}` from memory ({total} entries):\nmetadata: source=memory, manageable=true, usage={usage}\n\n{}",
            lines.join("\n\n")
        );
    }

    let status = match history.run.status {
        sessions_read_model::RecoveredTaskStatus::Running => "running",
        sessions_read_model::RecoveredTaskStatus::Completed => "completed",
        sessions_read_model::RecoveredTaskStatus::Failed => "failed",
        sessions_read_model::RecoveredTaskStatus::Cancelled => "cancelled",
    };
    let task = history.run.task.as_deref().unwrap_or("(task unavailable)");
    let detail = history
        .run
        .status_detail
        .as_deref()
        .unwrap_or(history.run.last_event_type.as_str());
    format!(
        "Recovered task ledger for `{run_id}` from memory:\nmetadata: source=memory, manageable=true, usage={usage}\n\n\
         status: {status}\n\
         task: {task}\n\
         last_event: {} at {}\n\
         detail: {detail}",
        history.run.last_event_type, history.run.last_event_at
    )
}
