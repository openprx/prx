//! Unified `/status` slash-command parser and localized read-only status formatter for `prx chat`.

use std::collections::HashSet;

use crate::agent::turn_contracts::ChatMode;
use crate::chat::action::{MainQueueStatus, ProviderWorkerStatus};
use crate::chat::awareness_client::{AwarenessDisableReason, AwarenessViewState};
use crate::chat::commands::mcp::McpStatusSnapshot;
use crate::chat::commands::{CommandContext, aware, mcp, project};
use crate::chat::session;
use crate::chat::sessions::SwitcherEntry;
use crate::chat::sessions::model::ManagedKind;
use crate::config::Config;
use crate::i18n::{LocaleId, catalog};
use crate::observability::awareness::sanitize_awareness_text;
use crate::security::AutonomyLevel;

/// Parsed `/status` slash command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusSlashCommand {
    Show,
    InvalidUsage,
}

#[must_use]
pub fn is_status_command(input: &str) -> bool {
    parse_status_slash_command(input).is_some()
}

#[must_use]
pub fn parse_status_slash_command(input: &str) -> Option<StatusSlashCommand> {
    let trimmed = input.trim();
    if trimmed == "/status" {
        return Some(StatusSlashCommand::Show);
    }
    let rest = trimmed.strip_prefix("/status")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(if rest.trim().is_empty() {
        StatusSlashCommand::Show
    } else {
        StatusSlashCommand::InvalidUsage
    })
}

/// Read-only point-in-time inputs rendered by `/status`.
pub struct ChatStatusInput<'a> {
    pub chat_session: &'a session::ChatSession,
    pub provider_name: &'a str,
    pub model_name: &'a str,
    pub model_level: Option<&'a str>,
    pub chat_mode: ChatMode,
    pub autonomy_level: AutonomyLevel,
    pub config: Option<&'a Config>,
    pub context_used_tokens: Option<usize>,
    pub context_window_tokens: Option<usize>,
    pub awareness_enabled: bool,
    pub awareness_disable_reason: Option<AwarenessDisableReason>,
    pub awareness_view: Option<&'a AwarenessViewState>,
    pub now_ms: i64,
    pub sessions_entries: &'a [SwitcherEntry],
    pub queue_status: MainQueueStatus,
    pub worker_status: &'a ProviderWorkerStatus,
    pub mcp_snapshot: &'a McpStatusSnapshot,
}

fn sanitize_status_text(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let redacted = crate::security::redaction::redact_provider_text(&collapsed);
    sanitize_awareness_text(crate::providers::redact_endpoint_userinfo(&redacted).as_ref())
}

fn format_context_usage(used: Option<usize>, window: Option<usize>, has_turns: bool) -> String {
    match (used, window.filter(|w| *w > 0)) {
        (Some(u), Some(w)) => {
            let wu = u64::try_from(w).unwrap_or(1).max(1);
            let pct = u64::try_from(u)
                .unwrap_or(0)
                .saturating_mul(100)
                .saturating_add(wu.saturating_sub(1))
                .saturating_div(wu)
                .min(100);
            format!("ctx: {pct}% ({u} / {w} tokens)")
        }
        (None, Some(w)) if !has_turns => format!("ctx: 0% (0 / {w} tokens)"),
        (None, Some(w)) => format!("ctx: \u{2013} (\u{2013} / {w} tokens)"),
        _ if !has_turns => "ctx: 0%".to_string(),
        _ => "ctx: \u{2013}".to_string(),
    }
}

fn count_chat_tasks(entries: &[SwitcherEntry]) -> (usize, usize) {
    let mut seen: HashSet<(String, String)> = HashSet::with_capacity(entries.len());
    let (mut active, mut history) = (0usize, 0usize);
    for entry in entries.iter().rev() {
        let is_task = [ManagedKind::Agent, ManagedKind::Shell, ManagedKind::Pty]
            .iter()
            .any(|k| entry.kind == k.as_str());
        if is_task && seen.insert(entry.scoped_key()) {
            if entry.is_terminal() {
                history = history.saturating_add(1);
            } else {
                active = active.saturating_add(1);
            }
        }
    }
    (active, history)
}

#[must_use]
pub fn format_chat_status(input: &ChatStatusInput<'_>) -> String {
    format_chat_status_in(input, crate::i18n::active_locale())
}

#[must_use]
pub fn format_chat_status_in(input: &ChatStatusInput<'_>, locale: LocaleId) -> String {
    let header = catalog::lookup_args(
        locale,
        "chat.cmd.status_header",
        &[("version", env!("CARGO_PKG_VERSION"))],
    );
    let session_id = sanitize_status_text(&input.chat_session.id);
    let clean_title = sanitize_status_text(&input.chat_session.title);
    let session_label = if clean_title.is_empty() {
        session_id
    } else {
        format!("{session_id} (\"{clean_title}\")")
    };
    let mode_label = catalog::lookup(
        locale,
        match input.chat_mode {
            ChatMode::Plan => "chat.mode.plan",
            ChatMode::Edit => "chat.mode.edit",
            ChatMode::Auto => "chat.mode.auto",
        },
    );
    let autonomy_label = catalog::lookup(
        locale,
        match input.autonomy_level {
            AutonomyLevel::ReadOnly => "chat.status.readonly_access",
            AutonomyLevel::Supervised => "chat.status.supervised_access",
            AutonomyLevel::Full => "chat.status.full_access",
        },
    );
    let project_label = input.config.map_or_else(
        || {
            let personal = catalog::lookup(locale, "chat.project.personal_name");
            match input.chat_session.working_dir.as_deref() {
                Some(wd) => format!("{personal} ({})", sanitize_status_text(wd)),
                None => personal,
            }
        },
        |cfg| sanitize_status_text(&project::format_project_inline_summary_in(cfg, locale)),
    );
    let session_block = catalog::lookup_args(
        locale,
        "chat.cmd.status_session_block",
        &[
            ("session", &session_label),
            ("mode", &mode_label),
            ("autonomy", &autonomy_label),
            ("project", &project_label),
        ],
    );

    let (raw_provider, matched_route) = input.config.map_or((input.provider_name, None), |cfg| {
        let (eff_provider, _, route) = crate::chat::model_commands::effective_route_attribution(
            input.provider_name,
            input.model_name,
            &cfg.model_routes,
        );
        (eff_provider, route)
    });
    let provider = sanitize_status_text(raw_provider);
    let model = matched_route.map_or_else(
        || sanitize_status_text(input.model_name),
        |route| {
            format!(
                "{} -> {}",
                sanitize_status_text(input.model_name),
                sanitize_status_text(route.model.trim())
            )
        },
    );
    let level_suffix = input
        .model_level
        .map(sanitize_status_text)
        .filter(|s| !s.is_empty())
        .map_or_else(String::new, |lvl| format!(" (level: {lvl})"));
    let turn_count = input.chat_session.turn_count();
    let context_str = format_context_usage(input.context_used_tokens, input.context_window_tokens, turn_count > 0);
    let summary = input.chat_session.token_usage_summary();
    let (turns, metered) = (turn_count.to_string(), summary.request_count.to_string());
    let prompt = session::format_token_count_compact(summary.prompt_tokens);
    let completion = session::format_token_count_compact(summary.completion_tokens);
    let prefix = if summary.has_estimates() { "~" } else { "" };
    let total = format!("{prefix}{}", session::format_token_count_compact(summary.total_tokens));
    let real = session::format_token_count_compact(summary.reported_tokens);
    let est = session::format_token_count_compact(summary.estimated_tokens);
    let cache_read = session::format_token_count_compact(summary.cache_read_input_tokens);
    let cache_write = session::format_token_count_compact(summary.cache_creation_input_tokens);
    let cost = session::format_session_cost(summary);
    let model_block = catalog::lookup_args(
        locale,
        "chat.cmd.status_model_block",
        &[
            ("provider", &provider),
            ("model", &model),
            ("level", &level_suffix),
            ("context", &context_str),
            ("turns", &turns),
            ("metered", &metered),
            ("total", &total),
            ("prompt", &prompt),
            ("completion", &completion),
            ("real", &real),
            ("est", &est),
            ("cache_read", &cache_read),
            ("cache_write", &cache_write),
            ("cost", &cost),
        ],
    );

    let instance_block = aware::format_awareness_section_for_status_in(
        input.awareness_enabled,
        input.awareness_disable_reason,
        input.awareness_view,
        input.now_ms,
        locale,
    );

    let (active_tasks, history_tasks) = count_chat_tasks(input.sessions_entries);
    let (active_str, history_str) = (active_tasks.to_string(), history_tasks.to_string());
    let task_hint = if active_tasks.saturating_add(history_tasks) > 0 {
        " (Ctrl+G)"
    } else {
        ""
    };
    let active_workers = input
        .worker_status
        .running
        .saturating_add(input.worker_status.cancelling)
        .saturating_add(input.worker_status.awaiting_commit);
    let queue_line = if input.queue_status.queued == 0 && active_workers == 0 {
        "idle (0 queued, 0 active workers)".to_string()
    } else {
        format!(
            "{} queued ({} priority), {active_workers} active workers (running {}, cancelling {}, awaiting commit {})",
            input.queue_status.queued,
            input.queue_status.priority,
            input.worker_status.running,
            input.worker_status.cancelling,
            input.worker_status.awaiting_commit
        )
    };
    let mcp_line = mcp::format_mcp_inline_summary_in(input.mcp_snapshot, locale);
    let tasks_block = catalog::lookup_args(
        locale,
        "chat.cmd.status_tasks_block",
        &[
            ("active", &active_str),
            ("history", &history_str),
            ("hint", task_hint),
            ("queue", &queue_line),
            ("mcp", &mcp_line),
        ],
    );

    [
        header,
        catalog::lookup(locale, "chat.cmd.status_section_session"),
        session_block,
        catalog::lookup(locale, "chat.cmd.status_section_model"),
        model_block,
        catalog::lookup(locale, "chat.cmd.status_section_instance"),
        instance_block,
        catalog::lookup(locale, "chat.cmd.status_section_tasks"),
        tasks_block,
    ]
    .join("\n")
}

#[must_use]
pub fn format_status_from_command_context(ctx: &CommandContext<'_>) -> String {
    let locale = crate::i18n::active_locale();
    let mcp_snapshot = mcp::snapshot_from_tools_registry_in(ctx.tools_registry, locale);
    let env_disabled = crate::chat::awareness_client::is_awareness_disabled_by_env();
    let now_ms = chrono::Utc::now().timestamp_millis();
    let local_view = (!env_disabled).then(|| aware::local_process_awareness_snapshot("local_process", now_ms));
    let worker_status = ProviderWorkerStatus::default();
    format_chat_status_in(
        &ChatStatusInput {
            chat_session: ctx.chat_session,
            provider_name: ctx.provider_name,
            model_name: ctx.model_name,
            model_level: None,
            chat_mode: ctx.chat_session.mode,
            autonomy_level: AutonomyLevel::Full,
            config: None,
            context_used_tokens: None,
            context_window_tokens: None,
            awareness_enabled: !env_disabled,
            awareness_disable_reason: env_disabled.then_some(AwarenessDisableReason::EnvOverride),
            awareness_view: local_view.as_deref(),
            now_ms,
            sessions_entries: &[],
            queue_status: MainQueueStatus::default(),
            worker_status: &worker_status,
            mcp_snapshot: &mcp_snapshot,
        },
        locale,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::commands::aware::sample_live_awareness_view_for_tests;
    use crate::chat::commands::mcp::McpServerStatusEntry;
    use crate::llm::route_decision::{TokenUsageSource, UsageSettlementClass};
    use chrono::Utc;

    #[test]
    fn parses_status_command_and_rejects_extra_args() {
        assert_eq!(parse_status_slash_command("/status"), Some(StatusSlashCommand::Show));
        assert_eq!(parse_status_slash_command(" /status "), Some(StatusSlashCommand::Show));
        assert_eq!(
            parse_status_slash_command("/status x"),
            Some(StatusSlashCommand::InvalidUsage)
        );
        assert_eq!(
            parse_status_slash_command("/status\tx"),
            Some(StatusSlashCommand::InvalidUsage)
        );
        assert_eq!(parse_status_slash_command("/statusx"), None);
        assert!(is_status_command("/status") && is_status_command("/status x") && !is_status_command("/statusx"));
    }

    #[test]
    fn formats_all_status_sections_in_en_and_zh_cn_and_redacts_secrets() {
        let mut chat_session =
            session::ChatSession::new("custom:https://user:secret_pw@api.example.com/v1", "claude-sonnet");
        chat_session.id = "sess-42".to_string();
        chat_session.title = "Status Cmd Audit".to_string();
        chat_session.add_user_turn("check status");
        chat_session.add_assistant_turn("ready", Vec::new());
        let mk_usage = |p, c, cw, cr, source, cost_usd, settlement_class| session::MainSessionTokenUsageRecord {
            root_agent: None,
            settlement_id: None,
            provider: "openrouter".to_string(),
            model: "claude-sonnet".to_string(),
            prompt_tokens: p,
            completion_tokens: c,
            total_tokens: p + c,
            cache_creation_input_tokens: cw,
            cache_read_input_tokens: cr,
            source,
            cost_usd,
            settlement_class,
        };
        let r1 = mk_usage(
            12_000,
            3_400,
            1_500,
            8_200,
            TokenUsageSource::Reported,
            Some(0.0425),
            None,
        );
        let r2 = mk_usage(
            300,
            100,
            0,
            0,
            TokenUsageSource::Estimated,
            None,
            Some(UsageSettlementClass::Subscription),
        );
        chat_session.token_usage_records.extend([r1, r2]);
        let now_ms = Utc::now().timestamp_millis();
        let live_view = sample_live_awareness_view_for_tests(now_ms);
        let ts = Utc::now();
        let mk_task = |seq, kind, status| SwitcherEntry {
            seq,
            kind,
            origin: "user",
            status,
            title: "t".to_string(),
            created_at: ts,
            updated_at: ts,
            token_usage_records: Vec::new(),
            idle_warning: false,
        };
        let entries = vec![mk_task(1, "agent", "running"), mk_task(2, "shell", "completed")];
        let mk_mcp = |n: &str, t: &str, s: &str, c| McpServerStatusEntry {
            name: n.to_string(),
            transport: t.to_string(),
            status: s.to_string(),
            tool_count: c,
            last_error: None,
        };
        let mcp_snap = McpStatusSnapshot::Available {
            servers: vec![
                mk_mcp("docs", "http", "healthy", 3),
                mk_mcp("local", "stdio", "configured", 0),
            ],
            config_error: None,
            initialized: true,
            last_refresh_at: None,
        };
        let worker_status = ProviderWorkerStatus::default();
        let mut input = ChatStatusInput {
            chat_session: &chat_session,
            provider_name: "custom:https://user:secret_pw@api.example.com/v1",
            model_name: "claude-sonnet",
            model_level: Some("high"),
            chat_mode: ChatMode::Edit,
            autonomy_level: AutonomyLevel::Full,
            config: None,
            context_used_tokens: Some(25_600),
            context_window_tokens: Some(128_000),
            awareness_enabled: true,
            awareness_disable_reason: None,
            awareness_view: Some(&live_view),
            now_ms: now_ms + 1_000,
            sessions_entries: &entries,
            queue_status: MainQueueStatus::default(),
            worker_status: &worker_status,
            mcp_snapshot: &mcp_snap,
        };
        let en = format_chat_status_in(&input, LocaleId::En);
        for needle in [
            env!("CARGO_PKG_VERSION"),
            "sess-42 (\"Status Cmd Audit\")",
            "ctx: 20% (25600 / 128000 tokens)",
            "~15.8k",
            "real 15.4k, est ~400",
            "read 8.2k, write 1.5k",
            "$0.0425 + subscription",
            "daemon:live",
            "RF:connected(1)",
            "Console:ready",
            "Flows:1 active",
            "active: 1, history: 1 (Ctrl+G)",
            "2 configured (1 healthy, 0 error/unavailable; 3 tools) [docs, local]",
        ] {
            assert!(en.contains(needle), "missing `{needle}` in:\n{en}");
        }
        assert!(
            !en.contains("secret_pw") && !en.contains("topsecret"),
            "userinfo leaked:\n{en}"
        );

        let zh = format_chat_status_in(&input, LocaleId::ZhCn);
        let zh_s = catalog::lookup(LocaleId::ZhCn, "chat.cmd.status_section_session");
        let zh_i = catalog::lookup(LocaleId::ZhCn, "chat.cmd.status_section_instance");
        assert_ne!(zh_s, catalog::lookup(LocaleId::En, "chat.cmd.status_section_session"));
        assert!(
            zh.contains(&zh_s) && zh.contains(&zh_i) && zh.contains("Ctrl+G"),
            "zh:\n{zh}"
        );

        input.awareness_enabled = false;
        input.awareness_disable_reason = Some(AwarenessDisableReason::SessionOff);
        assert!(format_chat_status_in(&input, LocaleId::En).contains("/aware off"));
    }

    #[test]
    fn status_renders_cross_provider_route_attribution_for_hint_model() {
        let chat_session = session::ChatSession::new("openai-codex", "hint:qwen4-fast");
        let mut cfg = Config::default();
        cfg.model_routes.push(crate::config::ModelRouteConfig {
            settings: Default::default(),
            hint: "qwen4-fast".into(),
            provider: "custom:https://user:secret_pw@example.test/v1".into(),
            model: "qwen4-35b-a3b".into(),
            api_key: None,
            credential_ref: None,
        });
        let worker_status = ProviderWorkerStatus::default();
        let mcp_snap = McpStatusSnapshot::Available {
            servers: Vec::new(),
            config_error: None,
            initialized: true,
            last_refresh_at: None,
        };
        let input = ChatStatusInput {
            chat_session: &chat_session,
            provider_name: "openai-codex",
            model_name: "hint:qwen4-fast",
            model_level: None,
            chat_mode: ChatMode::Auto,
            autonomy_level: AutonomyLevel::Full,
            config: Some(&cfg),
            context_used_tokens: None,
            context_window_tokens: Some(128_000),
            awareness_enabled: false,
            awareness_disable_reason: Some(AwarenessDisableReason::SessionOff),
            awareness_view: None,
            now_ms: 1_700_000_000_000,
            sessions_entries: &[],
            queue_status: MainQueueStatus::default(),
            worker_status: &worker_status,
            mcp_snapshot: &mcp_snap,
        };
        let rendered = format_chat_status_in(&input, LocaleId::En);
        assert!(
            rendered
                .contains("Model:      custom:https://[redacted]@example.test/v1 / hint:qwen4-fast -> qwen4-35b-a3b"),
            "expected cross-provider route attribution in /status:\n{rendered}"
        );
        assert!(!rendered.contains("openai-codex / hint:qwen4-fast"), "{rendered}");
        assert!(!rendered.contains("secret_pw"), "{rendered}");
    }
}
