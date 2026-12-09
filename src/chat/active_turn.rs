//! Operator commands handled while a provider turn is active (`/queue`, `/workers`, `/cost`, `/mcp`) and worker reports.

use super::input_queue::is_local_operator_input;
#[cfg(feature = "terminal-tui")]
use super::input_queue::{
    QueuedInputMessage, classify_input_priority, enqueue_input_message_and_return_priority_with_scheduler,
    format_input_backlog_report, input_priority_from_text, truncate_chars_for_queued_notice,
};
use super::provider_turns::request_provider_turn_cancel;
#[cfg(feature = "terminal-tui")]
use super::provider_turns::{provider_worker_status, publish_provider_worker_status};
#[cfg(feature = "terminal-tui")]
use super::session_glue::{
    DaemonControl, ReapedSessionLogArchive, handle_local_session_command, start_daemon_session_command,
};
#[cfg(feature = "terminal-tui")]
use super::session_glue::{is_daemon_session_command, local_session_command};
#[cfg(feature = "terminal-tui")]
use super::{commands, session};
use crate::providers::ChatMessage;
#[cfg(feature = "terminal-tui")]
use crate::tools::Tool;
use anyhow::Result;
#[cfg(feature = "terminal-tui")]
use tokio::sync::mpsc;

pub(super) fn is_queue_command(input: &str) -> bool {
    matches!(input.trim(), "/queue" | "/queue status")
}

#[cfg(feature = "terminal-tui")]
fn is_cost_command(input: &str) -> bool {
    input.trim() == "/cost"
}

pub(super) fn is_mcp_command(input: &str) -> bool {
    let trimmed = input.trim();
    trimmed == "/mcp" || trimmed.starts_with("/mcp ")
}

pub(super) fn is_workers_command(input: &str) -> bool {
    matches!(input.trim(), "/workers" | "/workers status")
        || !matches!(
            parse_workers_cancel_command(input),
            ProviderWorkerCancelCommand::NotCancel
        )
}

#[cfg(feature = "terminal-tui")]
pub(super) fn is_active_turn_local_command(input: &str) -> bool {
    let (_priority, content) = input_priority_from_text(input);
    is_queue_command(&content)
        || is_cost_command(&content)
        || is_mcp_command(&content)
        || commands::status::is_status_command(&content)
        || commands::project::is_read_only_project_command(&content)
        || commands::aware::is_aware_command(&content)
        || is_workers_command(&content)
        || local_session_command(&content).is_some()
        || matches!(
            crate::chat::sessions::parse_session_command(&content),
            Some(crate::chat::sessions::SessionCommand::Attach { .. } | crate::chat::sessions::SessionCommand::Detach)
        )
}

#[cfg(feature = "terminal-tui")]
struct ActiveTurnMirrorStatus {
    provider: String,
    model: String,
    model_level: Option<String>,
    chat_mode: crate::agent::turn_contracts::ChatMode,
    autonomy_level: crate::security::AutonomyLevel,
    context_used_tokens: Option<usize>,
    context_window_tokens: Option<usize>,
    awareness_view: Option<std::sync::Arc<super::awareness_client::AwarenessViewState>>,
    awareness_disable_reason: Option<super::awareness_client::AwarenessDisableReason>,
    sessions_cache: Vec<crate::chat::sessions::SwitcherEntry>,
}

#[cfg(feature = "terminal-tui")]
impl ActiveTurnMirrorStatus {
    fn from_tui_state(state: &super::tui::TuiState) -> Self {
        Self {
            provider: state.provider.clone(),
            model: state.model.clone(),
            model_level: state.model_level.clone(),
            chat_mode: state.chat_mode,
            autonomy_level: state.autonomy_level,
            context_used_tokens: state.context_used_tokens,
            context_window_tokens: state.context_window_tokens,
            awareness_view: state.awareness_view.clone(),
            awareness_disable_reason: state.awareness_disable_reason,
            sessions_cache: state.sessions_cache.clone(),
        }
    }
}

#[cfg(feature = "terminal-tui")]
pub(super) fn format_active_turn_local_notice(input: &str) -> String {
    let (_priority, content) = input_priority_from_text(input);
    let collapsed = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let preview = truncate_chars_for_queued_notice(&collapsed, 160);
    format!("local > {preview}")
}

#[allow(clippy::too_many_arguments)]
#[cfg(all(test, feature = "terminal-tui"))]
pub(super) async fn active_turn_local_command_output(
    msg: &crate::channels::traits::ChannelMessage,
    backlog: &std::collections::VecDeque<QueuedInputMessage>,
    scheduler: &crate::chat::turn_scheduler::TurnScheduler,
    chat_session: &session::ChatSession,
    provider_turn_workers: &crate::chat::turn_worker::ProviderTurnWorkerRegistry,
    chat_sessions: &mut crate::chat::sessions::ChatSessionsHandle,
    session_rings: &std::collections::HashMap<crate::chat::sessions::id::SessionId, crate::chat::sessions::SessionRing>,
    reaped_log_archive: &mut ReapedSessionLogArchive,
    reap_policy: &crate::chat::sessions::runtime::ReapPolicy,
    tools_registry: &[Box<dyn Tool>],
    daemon: DaemonControl<'_>,
) -> Option<String> {
    active_turn_local_command_output_with_mirror(
        msg,
        backlog,
        scheduler,
        chat_session,
        provider_turn_workers,
        chat_sessions,
        session_rings,
        reaped_log_archive,
        reap_policy,
        tools_registry,
        daemon,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "terminal-tui")]
async fn active_turn_local_command_output_with_mirror(
    msg: &crate::channels::traits::ChannelMessage,
    backlog: &std::collections::VecDeque<QueuedInputMessage>,
    scheduler: &crate::chat::turn_scheduler::TurnScheduler,
    chat_session: &session::ChatSession,
    provider_turn_workers: &crate::chat::turn_worker::ProviderTurnWorkerRegistry,
    chat_sessions: &mut crate::chat::sessions::ChatSessionsHandle,
    session_rings: &std::collections::HashMap<crate::chat::sessions::id::SessionId, crate::chat::sessions::SessionRing>,
    reaped_log_archive: &mut ReapedSessionLogArchive,
    reap_policy: &crate::chat::sessions::runtime::ReapPolicy,
    tools_registry: &[Box<dyn Tool>],
    daemon: DaemonControl<'_>,
    mirror: Option<&ActiveTurnMirrorStatus>,
) -> Option<String> {
    let (_priority, content) = classify_input_priority(msg);
    if is_queue_command(&content) {
        return Some(format_input_backlog_report(backlog, scheduler, 8));
    }
    if is_cost_command(&content) {
        return Some(commands::format_cost_feedback(chat_session));
    }
    if is_mcp_command(&content) {
        let rest = content.trim().strip_prefix("/mcp").unwrap_or_default().trim();
        if rest.is_empty() {
            return Some(commands::mcp::format_mcp_from_tools_registry(tools_registry));
        }
        return Some(crate::i18n::tr("chat.cmd.mcp_usage"));
    }
    if let Some(status_cmd) = commands::status::parse_status_slash_command(&content) {
        if status_cmd == commands::status::StatusSlashCommand::InvalidUsage {
            return Some(crate::i18n::tr("chat.cmd.status_usage"));
        }
        let locale = crate::i18n::active_locale();
        let mcp_snapshot = commands::mcp::snapshot_from_tools_registry_in(tools_registry, locale);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let (awareness_enabled, awareness_disable_reason, fallback_view) = mirror.map_or_else(
            || {
                let env_disabled = super::awareness_client::is_awareness_disabled_by_env();
                let enabled = !env_disabled && daemon.config.chat.awareness_enabled;
                let reason = if env_disabled {
                    Some(super::awareness_client::AwarenessDisableReason::EnvOverride)
                } else if !daemon.config.chat.awareness_enabled {
                    Some(super::awareness_client::AwarenessDisableReason::ConfigDisabled)
                } else {
                    None
                };
                let local_view = enabled.then(|| {
                    commands::aware::local_process_awareness_snapshot(daemon.config.workspace_id().into_owned(), now_ms)
                });
                (enabled, reason, local_view)
            },
            |m| {
                let enabled = m.awareness_view.as_ref().is_some_and(|v| v.enabled);
                (enabled, m.awareness_disable_reason, m.awareness_view.clone())
            },
        );
        let mut live_entries = crate::chat::sessions::focus::switcher_entries(&chat_sessions.snapshot().await);
        if live_entries.is_empty()
            && let Some(m) = mirror
            && !m.sessions_cache.is_empty()
        {
            live_entries.clone_from(&m.sessions_cache);
        }
        let mut queue_status = scheduler.status().main_queue_status();
        queue_status.queued = queue_status.queued.max(backlog.len());
        let worker_status = provider_worker_status(provider_turn_workers);
        let max_ctx = daemon.config.agent.compaction.max_context_tokens;
        let default_win = (max_ctx > 0).then_some(max_ctx);
        let provider_name = mirror
            .map(|m| m.provider.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&chat_session.provider);
        let model_name = mirror
            .map(|m| m.model.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&chat_session.model);
        return Some(commands::status::format_chat_status_in(
            &commands::status::ChatStatusInput {
                chat_session,
                provider_name,
                model_name,
                model_level: mirror.and_then(|m| m.model_level.as_deref()),
                chat_mode: mirror.map_or(chat_session.mode, |m| m.chat_mode),
                autonomy_level: mirror.map_or(daemon.config.autonomy.level, |m| m.autonomy_level),
                config: Some(daemon.config),
                context_used_tokens: mirror.and_then(|m| m.context_used_tokens),
                context_window_tokens: mirror.and_then(|m| m.context_window_tokens).or(default_win),
                awareness_enabled,
                awareness_disable_reason,
                awareness_view: fallback_view.as_deref(),
                now_ms,
                sessions_entries: &live_entries,
                queue_status,
                worker_status: &worker_status,
                mcp_snapshot: &mcp_snapshot,
            },
            locale,
        ));
    }
    if commands::project::is_read_only_project_command(&content) {
        return match commands::project::parse_project_slash_command(&content) {
            Some(commands::project::ProjectSlashCommand::List) => {
                Some(commands::project::format_project_list_for_config(daemon.config))
            }
            Some(commands::project::ProjectSlashCommand::Status) => {
                Some(commands::project::format_project_status_for_config(daemon.config))
            }
            _ => None,
        };
    }
    if let Some(aware_cmd) = commands::aware::parse_aware_slash_command(&content) {
        return match aware_cmd {
            commands::aware::AwareSlashCommand::OpenOrStatus | commands::aware::AwareSlashCommand::Status => {
                let env_disabled = super::awareness_client::is_awareness_disabled_by_env();
                let enabled = !env_disabled && daemon.config.chat.awareness_enabled;
                let reason = if env_disabled {
                    Some(super::awareness_client::AwarenessDisableReason::EnvOverride)
                } else if !daemon.config.chat.awareness_enabled {
                    Some(super::awareness_client::AwarenessDisableReason::ConfigDisabled)
                } else {
                    None
                };
                let now_ms = chrono::Utc::now().timestamp_millis();
                let fallback_view = enabled.then(|| {
                    let mut model = super::awareness_client::AwarenessLiveModel::new(false);
                    let scope = crate::observability::awareness::AwarenessCallerScope::tier1_owner(
                        daemon.config.workspace_id().into_owned(),
                        "local_process",
                    );
                    model.mark_daemon_unreachable(
                        super::awareness_client::DaemonConnectionStatus::OfflineLocal,
                        None,
                        crate::observability::awareness::AwarenessHub::global().snapshot(&scope),
                        now_ms,
                    );
                    model.snapshot_view()
                });
                Some(commands::aware::format_awareness_status_report(
                    enabled,
                    reason,
                    fallback_view.as_deref(),
                    now_ms,
                ))
            }
            commands::aware::AwareSlashCommand::On | commands::aware::AwareSlashCommand::Off
                if !is_local_operator_input(msg) =>
            {
                Some("This awareness command requires local terminal operator input.".to_owned())
            }
            commands::aware::AwareSlashCommand::On => Some(crate::i18n::tr("chat.aware.enabled_notice")),
            commands::aware::AwareSlashCommand::Off => Some(crate::i18n::tr("chat.aware.disabled_notice")),
            commands::aware::AwareSlashCommand::Invalid => Some(crate::i18n::tr("chat.aware.usage")),
        };
    }
    if is_workers_command(&content) {
        return Some(format_provider_worker_report(&provider_worker_status(
            provider_turn_workers,
        )));
    }
    if let Some(action) = local_session_command(&content) {
        if action.requires_local_operator() && !is_local_operator_input(msg) {
            return Some("This session command requires local terminal operator input.".to_owned());
        }
        if is_daemon_session_command(&action) {
            let local_fallback = if matches!(action, crate::chat::sessions::SessionCommand::DaemonSessions) {
                handle_local_session_command(
                    &crate::chat::sessions::SessionCommand::Sessions,
                    chat_sessions,
                    session_rings,
                    reaped_log_archive,
                    reap_policy,
                    tools_registry,
                )
                .await
            } else {
                None
            };
            return start_daemon_session_command(&action, local_fallback, &chat_sessions.daemon_requests(), daemon);
        }
        let output = handle_local_session_command(
            &action,
            chat_sessions,
            session_rings,
            reaped_log_archive,
            reap_policy,
            tools_registry,
        )
        .await;
        if matches!(action, crate::chat::sessions::SessionCommand::Sessions) {
            return output
                .map(|listing| super::session_glue::sessions_listing_with_current(&chat_session.id, &listing));
        }
        return output;
    }
    None
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "terminal-tui")]
pub(super) async fn process_active_turn_input_message(
    msg: impl Into<crate::runtime::h2_entry::ChatInput>,
    emit_chat_output: &mut impl FnMut(&str),
    backlog: &mut std::collections::VecDeque<QueuedInputMessage>,
    scheduler: &mut crate::chat::turn_scheduler::TurnScheduler,
    provider_turn_workers: &mut crate::chat::turn_worker::ProviderTurnWorkerRegistry,
    provider_turn_task_id: Option<crate::chat::turn_scheduler::TurnTaskId>,
    chat_dispatcher: &crate::chat::dispatcher::ChatDispatcher,
    chat_session: &session::ChatSession,
    chat_sessions: &mut crate::chat::sessions::ChatSessionsHandle,
    session_rings: &std::collections::HashMap<crate::chat::sessions::id::SessionId, crate::chat::sessions::SessionRing>,
    reaped_log_archive: &mut ReapedSessionLogArchive,
    reap_policy: &crate::chat::sessions::runtime::ReapPolicy,
    tools_registry: &[Box<dyn Tool>],
    daemon: DaemonControl<'_>,
    focus: Option<&mut super::session_glue::ActiveTurnFocusHandle<'_>>,
) {
    let input = msg.into();
    let msg = &input.message;
    if let Some((output, signal_cancel)) =
        active_turn_workers_cancel_output(msg, scheduler, provider_turn_workers, provider_turn_task_id)
    {
        emit_chat_output(&output);
        publish_provider_worker_status(chat_dispatcher, provider_turn_workers);
        dispatch_provider_worker_cancel_signal(chat_dispatcher, signal_cancel);
        return;
    }
    let mirror_status = if let Some(focus_handle) = focus {
        let (_priority, content) = classify_input_priority(msg);
        if let Some(parsed) = commands::aware::parse_aware_slash_command(&content)
            && is_local_operator_input(msg)
        {
            match parsed {
                commands::aware::AwareSlashCommand::OpenOrStatus | commands::aware::AwareSlashCommand::Status => {
                    let (enabled, disable_reason, live_view) = focus_handle.awareness_client.map_or_else(
                        || {
                            let guard = focus_handle.chat_mirror.lock();
                            (
                                guard.awareness_view.as_ref().is_some_and(|v| v.enabled),
                                guard.awareness_disable_reason,
                                guard.awareness_view.clone(),
                            )
                        },
                        |ac| (ac.is_enabled(), ac.disable_reason(), ac.current_view()),
                    );
                    if parsed == commands::aware::AwareSlashCommand::OpenOrStatus
                        && focus_handle.sessions_redraw_handle.is_some()
                        && enabled
                    {
                        super::views::open_awareness_view(
                            focus_handle.chat_mirror,
                            chat_dispatcher,
                            focus_handle.sessions_redraw_handle,
                            super::awareness_client::AwarenessSection::All,
                        );
                        return;
                    }
                    let report = commands::aware::format_awareness_status_report(
                        enabled,
                        disable_reason,
                        live_view.as_deref(),
                        chrono::Utc::now().timestamp_millis(),
                    );
                    emit_chat_output(&report);
                    return;
                }
                commands::aware::AwareSlashCommand::On => {
                    if let Some(ac) = focus_handle.awareness_client {
                        match ac.set_session_enabled(true) {
                            super::awareness_client::AwarenessToggleResult::Enabled => {
                                let latest = ac.current_view();
                                {
                                    let mut guard = focus_handle.chat_mirror.lock();
                                    guard.awareness_view = latest.clone();
                                    guard.awareness_disable_reason = None;
                                }
                                let _ = chat_dispatcher.dispatch_or_log(
                                    crate::chat::action::Action::AwarenessViewUpdated { view: latest },
                                    "chat.awareness_session_on",
                                );
                                if let Some(tx) = focus_handle.sessions_redraw_handle {
                                    let _ = tx.try_send(());
                                }
                                emit_chat_output(&crate::i18n::tr("chat.aware.enabled_notice"));
                            }
                            super::awareness_client::AwarenessToggleResult::BlockedByEnv => {
                                emit_chat_output(&crate::i18n::tr("chat.aware.blocked_by_env"));
                            }
                            super::awareness_client::AwarenessToggleResult::BlockedByOneShot
                            | super::awareness_client::AwarenessToggleResult::Disabled => {
                                emit_chat_output(&crate::i18n::tr("chat.aware.disabled_notice"));
                            }
                        }
                    } else {
                        emit_chat_output(&crate::i18n::tr("chat.aware.disabled_notice"));
                    }
                    return;
                }
                commands::aware::AwareSlashCommand::Off => {
                    let next_reason = focus_handle.awareness_client.map_or(
                        Some(super::awareness_client::AwarenessDisableReason::SessionOff),
                        |ac| {
                            let _ = ac.set_session_enabled(false);
                            ac.disable_reason()
                        },
                    );
                    super::views::close_awareness_view(
                        focus_handle.chat_mirror,
                        chat_dispatcher,
                        focus_handle.sessions_redraw_handle,
                    );
                    {
                        let mut guard = focus_handle.chat_mirror.lock();
                        guard.awareness_view = None;
                        guard.awareness_disable_reason = next_reason;
                    }
                    let _ = chat_dispatcher.dispatch_or_log(
                        crate::chat::action::Action::AwarenessViewUpdated { view: None },
                        "chat.awareness_session_off",
                    );
                    if let Some(tx) = focus_handle.sessions_redraw_handle {
                        let _ = tx.try_send(());
                    }
                    emit_chat_output(&crate::i18n::tr("chat.aware.disabled_notice"));
                    return;
                }
                commands::aware::AwareSlashCommand::Invalid => {
                    emit_chat_output(&crate::i18n::tr("chat.aware.usage"));
                    return;
                }
            }
        }
        if super::session_glue::try_handle_active_turn_focus_command(
            msg,
            focus_handle,
            chat_dispatcher,
            chat_sessions,
            session_rings,
            emit_chat_output,
        )
        .await
        {
            return;
        }
        Some(ActiveTurnMirrorStatus::from_tui_state(&focus_handle.chat_mirror.lock()))
    } else {
        None
    };
    if let Some(output) = active_turn_local_command_output_with_mirror(
        msg,
        backlog,
        scheduler,
        chat_session,
        provider_turn_workers,
        chat_sessions,
        session_rings,
        reaped_log_archive,
        reap_policy,
        tools_registry,
        daemon,
        mirror_status.as_ref(),
    )
    .await
    {
        emit_chat_output(&output);
        return;
    }
    // An assignment dispatched as `interrupt` ends the turn in flight first,
    // through the very same local path Ctrl+C uses. Two things this is not:
    // it is not a timeout — nothing measured a clock, somebody asked for it —
    // and it is not the daemon acting, which only recorded the disposition and
    // put the item at the head of its queue. `steer` deliberately does *not*
    // land here: it jumps the queue and leaves the running turn alone.
    if let Some(delivery) = crate::chat::sessions::assignment::delivered(&msg)
        && delivery.disposition.ends_the_turn_in_flight()
    {
        request_provider_turn_cancel(
            scheduler,
            provider_turn_workers,
            provider_turn_task_id,
            "daemon assignment interrupt",
        );
        dispatch_provider_worker_cancel_signal(chat_dispatcher, Some(ProviderWorkerCancelSignal::CancelRequested));
        publish_provider_worker_status(chat_dispatcher, provider_turn_workers);
    }
    // Everything else about an assignment is ordinary input: `queue` lands at
    // the back of the backlog, `steer` and `interrupt` at the front, because
    // their message carries the same `/now ` prefix a person types to do that.
    let _priority =
        enqueue_input_message_and_return_priority_with_scheduler(backlog, scheduler, input, chat_session.turns.len());
}

#[allow(clippy::too_many_arguments)]
#[cfg(feature = "terminal-tui")]
pub(super) async fn process_active_turn_input_batch<M: Into<crate::runtime::h2_entry::ChatInput>>(
    msg: impl Into<crate::runtime::h2_entry::ChatInput>,
    emit_chat_output: &mut impl FnMut(&str),
    input_rx: &mut mpsc::Receiver<M>,
    backlog: &mut std::collections::VecDeque<QueuedInputMessage>,
    scheduler: &mut crate::chat::turn_scheduler::TurnScheduler,
    provider_turn_workers: &mut crate::chat::turn_worker::ProviderTurnWorkerRegistry,
    provider_turn_task_id: Option<crate::chat::turn_scheduler::TurnTaskId>,
    chat_dispatcher: &crate::chat::dispatcher::ChatDispatcher,
    chat_session: &session::ChatSession,
    chat_sessions: &mut crate::chat::sessions::ChatSessionsHandle,
    session_rings: &std::collections::HashMap<crate::chat::sessions::id::SessionId, crate::chat::sessions::SessionRing>,
    reaped_log_archive: &mut ReapedSessionLogArchive,
    reap_policy: &crate::chat::sessions::runtime::ReapPolicy,
    tools_registry: &[Box<dyn Tool>],
    daemon: DaemonControl<'_>,
    mut focus: Option<&mut super::session_glue::ActiveTurnFocusHandle<'_>>,
) {
    process_active_turn_input_message(
        msg,
        emit_chat_output,
        backlog,
        scheduler,
        provider_turn_workers,
        provider_turn_task_id,
        chat_dispatcher,
        chat_session,
        chat_sessions,
        session_rings,
        reaped_log_archive,
        reap_policy,
        tools_registry,
        daemon,
        focus.as_deref_mut(),
    )
    .await;
    while let Ok(msg) = input_rx.try_recv() {
        process_active_turn_input_message(
            msg,
            emit_chat_output,
            backlog,
            scheduler,
            provider_turn_workers,
            provider_turn_task_id,
            chat_dispatcher,
            chat_session,
            chat_sessions,
            session_rings,
            reaped_log_archive,
            reap_policy,
            tools_registry,
            daemon,
            focus.as_deref_mut(),
        )
        .await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ProviderWorkerCancelCommand {
    NotCancel,
    Invalid(String),
    Cancel { sequence: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProviderWorkerCancelSignal {
    CancelRequested,
    CancelProviderTurn {
        task_id: crate::chat::turn_scheduler::TurnTaskId,
    },
}

pub(super) fn parse_workers_cancel_command(input: &str) -> ProviderWorkerCancelCommand {
    let mut parts = input.split_whitespace();
    if parts.next() != Some("/workers") {
        return ProviderWorkerCancelCommand::NotCancel;
    }
    let Some(verb) = parts.next() else {
        return ProviderWorkerCancelCommand::NotCancel;
    };
    if !matches!(verb, "cancel" | "stop") {
        return ProviderWorkerCancelCommand::NotCancel;
    }
    let Some(target) = parts.next() else {
        return ProviderWorkerCancelCommand::Invalid("missing worker id".to_string());
    };
    if parts.next().is_some() {
        return ProviderWorkerCancelCommand::Invalid("expected exactly one worker id".to_string());
    }
    match parse_provider_worker_sequence(target) {
        Ok(sequence) => ProviderWorkerCancelCommand::Cancel { sequence },
        Err(error) => ProviderWorkerCancelCommand::Invalid(error),
    }
}

fn parse_provider_worker_sequence(target: &str) -> Result<u64, String> {
    let raw = target
        .strip_prefix("w#")
        .or_else(|| target.strip_prefix("W#"))
        .or_else(|| target.strip_prefix('#'))
        .unwrap_or(target);
    if raw.is_empty() {
        return Err("empty worker id".to_string());
    }
    let sequence = raw
        .parse::<u64>()
        .map_err(|_| format!("invalid worker id {target:?}"))?;
    if sequence == 0 {
        return Err("worker id must be greater than zero".to_string());
    }
    Ok(sequence)
}

#[cfg(feature = "terminal-tui")]
pub(super) fn active_turn_workers_cancel_output(
    msg: &crate::channels::traits::ChannelMessage,
    scheduler: &mut crate::chat::turn_scheduler::TurnScheduler,
    workers: &mut crate::chat::turn_worker::ProviderTurnWorkerRegistry,
    provider_turn_task_id: Option<crate::chat::turn_scheduler::TurnTaskId>,
) -> Option<(String, Option<ProviderWorkerCancelSignal>)> {
    let (_priority, content) = classify_input_priority(msg);
    provider_workers_cancel_output_for_input(msg, &content, scheduler, workers, provider_turn_task_id)
}

pub(super) fn provider_workers_cancel_output_for_input(
    source: &crate::channels::traits::ChannelMessage,
    input: &str,
    scheduler: &mut crate::chat::turn_scheduler::TurnScheduler,
    workers: &mut crate::chat::turn_worker::ProviderTurnWorkerRegistry,
    provider_turn_task_id: Option<crate::chat::turn_scheduler::TurnTaskId>,
) -> Option<(String, Option<ProviderWorkerCancelSignal>)> {
    match parse_workers_cancel_command(input) {
        ProviderWorkerCancelCommand::NotCancel => None,
        ProviderWorkerCancelCommand::Invalid(error) => Some((
            format!("Workers cancel failed: {error}.\nUsage: /workers cancel w#N"),
            None,
        )),
        ProviderWorkerCancelCommand::Cancel { sequence } => {
            if !is_local_operator_input(source) {
                return Some((
                    "Cancelling a provider worker requires local terminal operator input.".to_owned(),
                    None,
                ));
            }
            let Some(worker) = workers
                .snapshot()
                .into_iter()
                .find(|worker| worker.sequence == sequence)
            else {
                return Some((
                    format!("Workers cancel failed: provider worker w#{sequence} is not retained."),
                    None,
                ));
            };
            if !matches!(
                worker.state,
                crate::chat::turn_worker::ProviderTurnWorkerState::Running
                    | crate::chat::turn_worker::ProviderTurnWorkerState::Cancelling
            ) {
                return Some((
                    format!(
                        "Workers cancel ignored: provider worker w#{sequence} is already {}.",
                        provider_turn_worker_state_label(worker.state)
                    ),
                    None,
                ));
            }
            request_provider_turn_cancel(
                scheduler,
                workers,
                Some(worker.task_id),
                "workers cancel command during active turn",
            );
            let state = workers
                .worker(worker.task_id)
                .map(|worker| provider_turn_worker_state_label(worker.state))
                .unwrap_or("unknown");
            Some((
                format!(
                    "Requested cancellation for provider worker w#{sequence} task={} kind={} state={state}.",
                    worker.task_id.get(),
                    provider_turn_worker_kind_label(worker.kind),
                ),
                Some(
                    if provider_turn_task_id == Some(worker.task_id)
                        && worker.kind == crate::chat::turn_worker::ProviderTurnWorkerKind::ForegroundAwaited
                    {
                        ProviderWorkerCancelSignal::CancelRequested
                    } else {
                        ProviderWorkerCancelSignal::CancelProviderTurn {
                            task_id: worker.task_id,
                        }
                    },
                ),
            ))
        }
    }
}

pub(super) fn dispatch_provider_worker_cancel_signal(
    chat_dispatcher: &crate::chat::dispatcher::ChatDispatcher,
    signal_cancel: Option<ProviderWorkerCancelSignal>,
) {
    let Some(signal) = signal_cancel else {
        return;
    };
    let action = match signal {
        ProviderWorkerCancelSignal::CancelRequested => crate::chat::action::Action::CancelRequested,
        ProviderWorkerCancelSignal::CancelProviderTurn { task_id } => {
            crate::chat::action::Action::CancelProviderTurn { task_id }
        }
    };
    let _ = chat_dispatcher.dispatch_or_log(action, "chat.workers_cancel_provider_turn");
}

const fn provider_turn_worker_kind_label(kind: crate::chat::turn_worker::ProviderTurnWorkerKind) -> &'static str {
    match kind {
        crate::chat::turn_worker::ProviderTurnWorkerKind::ForegroundAwaited => "foreground_awaited",
        crate::chat::turn_worker::ProviderTurnWorkerKind::Detached => "detached",
    }
}

const fn provider_turn_worker_state_label(state: crate::chat::turn_worker::ProviderTurnWorkerState) -> &'static str {
    match state {
        crate::chat::turn_worker::ProviderTurnWorkerState::Running => "running",
        crate::chat::turn_worker::ProviderTurnWorkerState::Cancelling => "cancelling",
        crate::chat::turn_worker::ProviderTurnWorkerState::AwaitingCommit(_) => "awaiting_commit",
        crate::chat::turn_worker::ProviderTurnWorkerState::Committed => "committed",
        crate::chat::turn_worker::ProviderTurnWorkerState::Cancelled => "cancelled",
        crate::chat::turn_worker::ProviderTurnWorkerState::Failed => "failed",
    }
}

pub(super) fn format_provider_worker_report(status: &crate::chat::action::ProviderWorkerStatus) -> String {
    if status.running == 0
        && status.cancelling == 0
        && status.awaiting_commit == 0
        && status.finalized_payloads == 0
        && status.rows.is_empty()
    {
        return "No main provider workers are active.".to_string();
    }

    let mut lines = vec![format!(
        "Main provider workers: {} running, {} cancelling, {} awaiting commit, {} finalized payloads, {} finalized tokens.",
        status.running,
        status.cancelling,
        status.awaiting_commit,
        status.finalized_payloads,
        format_worker_tokens_compact(status.finalized_total_tokens),
    )];
    let active_rows: Vec<_> = status.rows.iter().filter(|row| row.is_active()).collect();
    if active_rows.is_empty() {
        lines.push("No active worker rows are currently retained.".to_string());
        return lines.join("\n");
    }
    for row in active_rows {
        lines.push(format_provider_worker_report_row(row));
    }
    lines.join("\n")
}

fn format_provider_worker_report_row(row: &crate::chat::action::ProviderWorkerStatusRow) -> String {
    use crate::chat::action::ProviderWorkerRowState;

    let state = match row.state {
        ProviderWorkerRowState::Running => "running",
        ProviderWorkerRowState::Cancelling => "cancelling",
        ProviderWorkerRowState::AwaitingCommit => "awaiting_commit",
        ProviderWorkerRowState::Committed => "committed",
        ProviderWorkerRowState::Cancelled => "cancelled",
        ProviderWorkerRowState::Failed => "failed",
    };
    let elapsed = format_provider_worker_elapsed(row.started_at_ms);
    let mut line = format!(
        "- w#{} task={} kind={} state={} completion={} elapsed={elapsed}",
        row.sequence,
        row.task_id,
        crate::chat::action::provider_worker_row_kind_label(row.kind),
        state,
        if row.completion_ready { "ready" } else { "pending" },
    );
    if let Some(tokens) = row.finalized_total_tokens.filter(|tokens| *tokens > 0) {
        line.push_str(" tokens=");
        line.push_str(&format_worker_tokens_compact(tokens));
    }
    line
}

fn format_provider_worker_elapsed(started_at_ms: i64) -> String {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let elapsed_ms = now_ms.saturating_sub(started_at_ms).max(0);
    let elapsed_secs = u64::try_from(elapsed_ms / 1000).unwrap_or_default();
    crate::chat::sessions::model::format_elapsed_compact(elapsed_secs)
}

pub(super) fn format_worker_tokens_compact(tokens: u64) -> String {
    if tokens >= 1_000 {
        let whole = tokens / 1_000;
        let decimal = (tokens % 1_000) / 100;
        if decimal == 0 {
            format!("{whole}k")
        } else {
            format!("{whole}.{decimal}k")
        }
    } else {
        tokens.to_string()
    }
}

pub(super) fn rollback_cancelled_turn_history(history: &mut Vec<ChatMessage>, len_before_user_turn: usize) {
    history.truncate(len_before_user_turn);
}

#[cfg(all(test, feature = "terminal-tui"))]
mod tests {
    use super::*;
    use crate::channels::traits::{ChannelMessage, ChatKind};
    use crate::chat::dispatcher::ChatDispatcher;
    use crate::chat::input_queue::enqueue_input_message_and_return_priority;
    use crate::config::{Config, McpConfig, McpServerConfig, McpTransport};
    use crate::security::SecurityPolicy;
    use crate::tools::McpTool;
    use std::collections::{BTreeMap, HashMap, VecDeque};
    use std::sync::Arc;

    fn local_terminal_msg(content: &str) -> ChannelMessage {
        ChannelMessage {
            id: "test-msg".to_string(),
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
    async fn active_turn_mcp_command_returns_cached_snapshot_without_queueing() {
        assert!(is_mcp_command("/mcp"));
        assert!(is_mcp_command("  /mcp  "));
        assert!(is_mcp_command("/mcp extra"));
        assert!(!is_mcp_command("/mcpx"));
        assert!(is_active_turn_local_command("/mcp"));
        assert!(is_active_turn_local_command("/mcp extra"));
        assert!(is_active_turn_local_command("/now /mcp"));
        assert_eq!(format_active_turn_local_notice("/now /mcp"), "local > /mcp");

        let tmp = tempfile::tempdir().expect("test: tempdir");
        let mut mcp_cfg = McpConfig::default();
        mcp_cfg.servers.insert(
            "qa-echo".to_string(),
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
        mcp_cfg.servers.insert(
            "qa-empty".to_string(),
            McpServerConfig {
                transport: McpTransport::Http,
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
            .test_publish_tools("qa-echo", &["ping"])
            .expect("test: publish qa-echo tools");
        mcp_tool
            .test_publish_tools("qa-empty", &[])
            .expect("test: publish qa-empty tools");
        let tools_registry: Vec<Box<dyn Tool>> = vec![crate::tools::ArcDelegatingTool::boxed(Arc::new(mcp_tool))];

        let mut backlog = VecDeque::new();
        let _ = enqueue_input_message_and_return_priority(&mut backlog, local_terminal_msg("queued prompt"));
        let scheduler = crate::chat::turn_scheduler::TurnScheduler::new();
        let chat_session = session::ChatSession::new("mock", "prx-model");
        let provider_turn_workers = crate::chat::turn_worker::ProviderTurnWorkerRegistry::new();
        let mut chat_sessions =
            crate::chat::sessions::ChatSessionsHandle::new(Arc::new(tokio::sync::RwLock::new(Vec::new())));
        let session_rings = HashMap::new();
        let mut reaped_log_archive = ReapedSessionLogArchive::default();
        let reap_policy = crate::chat::sessions::runtime::ReapPolicy::default();
        let daemon_config = Config::default();
        let (daemon_dispatcher, _daemon_rx) = ChatDispatcher::new();

        let out = active_turn_local_command_output(
            &local_terminal_msg("/mcp"),
            &backlog,
            &scheduler,
            &chat_session,
            &provider_turn_workers,
            &mut chat_sessions,
            &session_rings,
            &mut reaped_log_archive,
            &reap_policy,
            &tools_registry,
            DaemonControl {
                config: &daemon_config,
                dispatcher: &daemon_dispatcher,
                redraw_tx: None,
            },
        )
        .await
        .expect("test: /mcp should return immediate output during active turn");

        let expected_header = crate::i18n::tr_args("chat.cmd.mcp_header", &[("count", "2")]);
        assert!(out.contains(&expected_header), "{out}");
        assert!(out.contains("qa-echo (stdio,"), "{out}");
        assert!(out.contains("qa-empty (http,"), "{out}");
        assert!(
            !out.contains("MCP diagnostics unavailable"),
            "active-turn /mcp through ArcDelegatingTool must not fall back to Unavailable: {out}"
        );
        assert_eq!(backlog.len(), 1, "/mcp must not mutate queued input backlog");

        let usage = active_turn_local_command_output(
            &local_terminal_msg("/mcp extra"),
            &backlog,
            &scheduler,
            &chat_session,
            &provider_turn_workers,
            &mut chat_sessions,
            &session_rings,
            &mut reaped_log_archive,
            &reap_policy,
            &tools_registry,
            DaemonControl {
                config: &daemon_config,
                dispatcher: &daemon_dispatcher,
                redraw_tx: None,
            },
        )
        .await
        .expect("test: /mcp extra should return immediate usage");
        assert_eq!(usage, crate::i18n::tr("chat.cmd.mcp_usage"));
    }

    #[tokio::test]
    async fn active_turn_status_command_renders_live_snapshot_without_queueing() {
        assert!(is_active_turn_local_command("/status"));
        assert!(is_active_turn_local_command("/status extra"));
        assert!(is_active_turn_local_command("/now /status"));
        assert_eq!(format_active_turn_local_notice("/now /status"), "local > /status");

        let mut backlog = VecDeque::new();
        let _ = enqueue_input_message_and_return_priority(&mut backlog, local_terminal_msg("queued prompt"));
        let mut scheduler = crate::chat::turn_scheduler::TurnScheduler::new();
        let mut chat_session = session::ChatSession::new("openrouter", "claude-sonnet");
        chat_session.id = "active-turn-sess".to_string();
        chat_session.add_user_turn("first turn");
        let mut provider_turn_workers = crate::chat::turn_worker::ProviderTurnWorkerRegistry::new();
        let mut chat_sessions =
            crate::chat::sessions::ChatSessionsHandle::new(Arc::new(tokio::sync::RwLock::new(Vec::new())));
        let session_rings = HashMap::new();
        let mut reaped_log_archive = ReapedSessionLogArchive::default();
        let reap_policy = crate::chat::sessions::runtime::ReapPolicy::default();
        let tools_registry: Vec<Box<dyn Tool>> = Vec::new();
        let daemon_config = Config::default();
        let (daemon_dispatcher, _daemon_rx) = ChatDispatcher::new();

        let now_ms = chrono::Utc::now().timestamp_millis();
        let live_view = crate::chat::commands::aware::sample_live_awareness_view_for_tests(now_ms);
        let mut tui_state = crate::chat::tui::TuiState::new("openrouter", "claude-sonnet");
        tui_state.model_level = Some("high".to_string());
        tui_state.context_used_tokens = Some(16_000);
        tui_state.context_window_tokens = Some(128_000);
        tui_state.awareness_view = Some(live_view);
        let chat_mirror = Arc::new(parking_lot::Mutex::new(tui_state));
        let mut attached_follow = None;
        let mut attached_follow_seq = None;
        let mut emitted = Vec::new();

        process_active_turn_input_message(
            local_terminal_msg("/now /status"),
            &mut |text| emitted.push(text.to_string()),
            &mut backlog,
            &mut scheduler,
            &mut provider_turn_workers,
            None,
            &daemon_dispatcher,
            &chat_session,
            &mut chat_sessions,
            &session_rings,
            &mut reaped_log_archive,
            &reap_policy,
            &tools_registry,
            DaemonControl {
                config: &daemon_config,
                dispatcher: &daemon_dispatcher,
                redraw_tx: None,
            },
            Some(&mut crate::chat::session_glue::ActiveTurnFocusHandle {
                attached_follow: &mut attached_follow,
                attached_follow_seq: &mut attached_follow_seq,
                chat_mirror: &chat_mirror,
                sessions_redraw_handle: None,
                awareness_client: None,
            }),
        )
        .await;

        assert_eq!(emitted.len(), 1, "active-turn /status must emit one immediate report");
        let report = emitted.first().expect("test: expected emitted status report");
        assert!(report.contains("active-turn-sess"), "session id missing:\n{report}");
        assert!(
            report.contains("openrouter / claude-sonnet (level: high)"),
            "model/level missing:\n{report}"
        );
        assert!(
            report.contains("ctx: 13% (16000 / 128000 tokens)"),
            "live mirror context missing:\n{report}"
        );
        assert!(
            report.contains("daemon:live") && report.contains("RF:connected(1)"),
            "live awareness missing:\n{report}"
        );
        assert!(report.contains("1 queued"), "queued backlog count missing:\n{report}");
        assert_eq!(backlog.len(), 1, "/status must never enqueue onto turn backlog");

        let usage = active_turn_local_command_output(
            &local_terminal_msg("/status extra"),
            &backlog,
            &scheduler,
            &chat_session,
            &provider_turn_workers,
            &mut chat_sessions,
            &session_rings,
            &mut reaped_log_archive,
            &reap_policy,
            &tools_registry,
            DaemonControl {
                config: &daemon_config,
                dispatcher: &daemon_dispatcher,
                redraw_tx: None,
            },
        )
        .await
        .expect("test: /status extra should return immediate usage");
        assert_eq!(usage, crate::i18n::tr("chat.cmd.status_usage"));
    }

    #[tokio::test]
    async fn active_turn_aware_on_and_off_toggle_immediately_without_queueing() {
        for cmd in [
            "/aware",
            "/aware status",
            "/aware on",
            "/aware off",
            "/aware invalid",
            "/now /aware on",
            "/now /aware off",
        ] {
            assert!(is_active_turn_local_command(cmd), "must classify as local: {cmd}");
        }
        assert_eq!(format_active_turn_local_notice("/aware on"), "local > /aware on");
        assert_eq!(format_active_turn_local_notice("/aware off"), "local > /aware off");
        assert_eq!(format_active_turn_local_notice("/now /aware on"), "local > /aware on");

        let tmp = tempfile::tempdir().expect("test: tempdir");
        let mut daemon_config = Config::default();
        daemon_config.config_path = tmp.path().join("config.toml");
        daemon_config.workspace_dir = tmp.path().join("workspace");
        let awareness_client = crate::chat::awareness_client::DaemonAwarenessClient::start_with_hub(
            &daemon_config,
            "active-turn-aware-sess",
            false,
            false,
            crate::observability::awareness::AwarenessHub::new(),
        );

        let mut backlog = VecDeque::new();
        let mut scheduler = crate::chat::turn_scheduler::TurnScheduler::new();
        let chat_session = session::ChatSession::new("openai-codex", "gpt-6.2-sol");
        let mut provider_turn_workers = crate::chat::turn_worker::ProviderTurnWorkerRegistry::new();
        let mut chat_sessions =
            crate::chat::sessions::ChatSessionsHandle::new(Arc::new(tokio::sync::RwLock::new(Vec::new())));
        let session_rings = HashMap::new();
        let mut reaped_log_archive = ReapedSessionLogArchive::default();
        let reap_policy = crate::chat::sessions::runtime::ReapPolicy::default();
        let tools_registry: Vec<Box<dyn Tool>> = Vec::new();
        let (daemon_dispatcher, mut daemon_rx) = ChatDispatcher::new();
        let (redraw_tx, mut redraw_rx) = mpsc::channel(4);

        let chat_mirror = Arc::new(parking_lot::Mutex::new(crate::chat::tui::TuiState::new(
            "openai-codex",
            "gpt-6.2-sol",
        )));
        let mut attached_follow = None;
        let mut attached_follow_seq = None;
        let mut emitted = Vec::new();

        // 1. `/aware on` during an active turn immediately pins the top INSTANCE ribbon.
        process_active_turn_input_message(
            local_terminal_msg("/aware on"),
            &mut |text| emitted.push(text.to_string()),
            &mut backlog,
            &mut scheduler,
            &mut provider_turn_workers,
            None,
            &daemon_dispatcher,
            &chat_session,
            &mut chat_sessions,
            &session_rings,
            &mut reaped_log_archive,
            &reap_policy,
            &tools_registry,
            DaemonControl {
                config: &daemon_config,
                dispatcher: &daemon_dispatcher,
                redraw_tx: Some(&redraw_tx),
            },
            Some(&mut crate::chat::session_glue::ActiveTurnFocusHandle {
                attached_follow: &mut attached_follow,
                attached_follow_seq: &mut attached_follow_seq,
                chat_mirror: &chat_mirror,
                sessions_redraw_handle: Some(&redraw_tx),
                awareness_client: Some(&awareness_client),
            }),
        )
        .await;

        assert_eq!(emitted, vec![crate::i18n::tr("chat.aware.enabled_notice")]);
        assert!(
            chat_mirror
                .lock()
                .awareness_view
                .as_ref()
                .is_some_and(|v| v.should_show_ribbon()),
            "mirror awareness_view must immediately pin the ribbon during active turn"
        );
        assert_eq!(chat_mirror.lock().awareness_disable_reason, None);
        assert!(redraw_rx.try_recv().is_ok(), "must trigger immediate TUI redraw");
        assert!(backlog.is_empty(), "/aware on must never enter queued backlog");
        assert_eq!(scheduler.status().main_queue_status().queued, 0);

        // 2. `/aware off` during the active turn immediately unpins & disables awareness.
        emitted.clear();
        process_active_turn_input_message(
            local_terminal_msg("/aware off"),
            &mut |text| emitted.push(text.to_string()),
            &mut backlog,
            &mut scheduler,
            &mut provider_turn_workers,
            None,
            &daemon_dispatcher,
            &chat_session,
            &mut chat_sessions,
            &session_rings,
            &mut reaped_log_archive,
            &reap_policy,
            &tools_registry,
            DaemonControl {
                config: &daemon_config,
                dispatcher: &daemon_dispatcher,
                redraw_tx: Some(&redraw_tx),
            },
            Some(&mut crate::chat::session_glue::ActiveTurnFocusHandle {
                attached_follow: &mut attached_follow,
                attached_follow_seq: &mut attached_follow_seq,
                chat_mirror: &chat_mirror,
                sessions_redraw_handle: Some(&redraw_tx),
                awareness_client: Some(&awareness_client),
            }),
        )
        .await;

        assert_eq!(emitted, vec![crate::i18n::tr("chat.aware.disabled_notice")]);
        assert!(!awareness_client.is_enabled());
        assert!(chat_mirror.lock().awareness_view.is_none());
        assert_eq!(
            chat_mirror.lock().awareness_disable_reason,
            Some(crate::chat::awareness_client::AwarenessDisableReason::SessionOff)
        );
        assert!(redraw_rx.try_recv().is_ok(), "must trigger immediate TUI redraw");
        assert!(backlog.is_empty(), "/aware off must never enter queued backlog");

        // 3. Re-enabling `/aware on` from disabled state during the same active turn pins immediately.
        emitted.clear();
        process_active_turn_input_message(
            local_terminal_msg("/aware on"),
            &mut |text| emitted.push(text.to_string()),
            &mut backlog,
            &mut scheduler,
            &mut provider_turn_workers,
            None,
            &daemon_dispatcher,
            &chat_session,
            &mut chat_sessions,
            &session_rings,
            &mut reaped_log_archive,
            &reap_policy,
            &tools_registry,
            DaemonControl {
                config: &daemon_config,
                dispatcher: &daemon_dispatcher,
                redraw_tx: Some(&redraw_tx),
            },
            Some(&mut crate::chat::session_glue::ActiveTurnFocusHandle {
                attached_follow: &mut attached_follow,
                attached_follow_seq: &mut attached_follow_seq,
                chat_mirror: &chat_mirror,
                sessions_redraw_handle: Some(&redraw_tx),
                awareness_client: Some(&awareness_client),
            }),
        )
        .await;

        assert_eq!(emitted, vec![crate::i18n::tr("chat.aware.enabled_notice")]);
        assert!(
            chat_mirror
                .lock()
                .awareness_view
                .as_ref()
                .is_some_and(|v| v.should_show_ribbon()),
            "re-enabling /aware on from None must synchronously populate a pinned view"
        );
        assert!(backlog.is_empty());

        // 4. Invalid `/aware bogus` emits usage without queueing.
        emitted.clear();
        process_active_turn_input_message(
            local_terminal_msg("/aware bogus"),
            &mut |text| emitted.push(text.to_string()),
            &mut backlog,
            &mut scheduler,
            &mut provider_turn_workers,
            None,
            &daemon_dispatcher,
            &chat_session,
            &mut chat_sessions,
            &session_rings,
            &mut reaped_log_archive,
            &reap_policy,
            &tools_registry,
            DaemonControl {
                config: &daemon_config,
                dispatcher: &daemon_dispatcher,
                redraw_tx: Some(&redraw_tx),
            },
            Some(&mut crate::chat::session_glue::ActiveTurnFocusHandle {
                attached_follow: &mut attached_follow,
                attached_follow_seq: &mut attached_follow_seq,
                chat_mirror: &chat_mirror,
                sessions_redraw_handle: Some(&redraw_tx),
                awareness_client: Some(&awareness_client),
            }),
        )
        .await;
        assert_eq!(emitted, vec![crate::i18n::tr("chat.aware.usage")]);
        assert!(backlog.is_empty());
        assert!(
            daemon_rx.try_recv().is_ok(),
            "dispatcher must receive awareness updates"
        );

        awareness_client.shutdown().await;
    }
}
