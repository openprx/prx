//! `/aware [status|on|off]` slash-command parser and concise status formatter (`PRX-REQ-AWARE-01`).

use super::CommandArgCandidate;
use crate::chat::awareness_client::{AwarenessDisableReason, AwarenessViewState, DaemonConnectionStatus};
use crate::i18n::{LocaleId, catalog};
use crate::observability::awareness::{
    ChannelConnectionState, ChannelStateSnapshot, CircuitBreakerState, RedactedOperationalState, ScheduleRunStatus,
    sanitize_awareness_text,
};

/// Slash-menu argument candidates for `/aware`.
pub const AWARE_CANDIDATES: &[CommandArgCandidate] = &[
    CommandArgCandidate {
        value: "status",
        description: "Show current status",
    },
    CommandArgCandidate {
        value: "on",
        description: "Enable instance awareness in this session",
    },
    CommandArgCandidate {
        value: "off",
        description: "Disable instance awareness in this session",
    },
];

/// Parsed `/aware` slash command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AwareSlashCommand {
    /// Bare `/aware` — opens the read-only `FocusTarget::Awareness` drawer in TUI (or prints status when disabled/plain).
    OpenOrStatus,
    /// `/aware status` — prints concise read-only status summary without stealing TUI focus.
    Status,
    /// `/aware on` — dynamically enables awareness in the current session.
    On,
    /// `/aware off` — dynamically disables awareness (`0` rows, `0` background polling, `0` summary tokens).
    Off,
    /// Unrecognized subcommand — print usage hint.
    Invalid,
}

#[must_use]
pub fn is_aware_command(input: &str) -> bool {
    let trimmed = input.trim();
    trimmed == "/aware" || trimmed.starts_with("/aware ")
}

#[must_use]
pub fn is_read_only_aware_command(input: &str) -> bool {
    matches!(
        parse_aware_slash_command(input),
        Some(AwareSlashCommand::OpenOrStatus | AwareSlashCommand::Status)
    )
}

#[must_use]
pub fn parse_aware_slash_command(input: &str) -> Option<AwareSlashCommand> {
    let trimmed = input.trim();
    if !is_aware_command(trimmed) {
        return None;
    }
    let rest = trimmed.strip_prefix("/aware").unwrap_or_default().trim();
    if rest.is_empty() {
        Some(AwareSlashCommand::OpenOrStatus)
    } else if rest.eq_ignore_ascii_case("status") {
        Some(AwareSlashCommand::Status)
    } else if rest.eq_ignore_ascii_case("on") {
        Some(AwareSlashCommand::On)
    } else if rest.eq_ignore_ascii_case("off") {
        Some(AwareSlashCommand::Off)
    } else {
        Some(AwareSlashCommand::Invalid)
    }
}

#[must_use]
pub fn format_disable_reason(reason: AwarenessDisableReason) -> String {
    match reason {
        AwarenessDisableReason::EnvOverride => crate::i18n::tr("chat.aware.reason.env"),
        AwarenessDisableReason::ConfigDisabled => crate::i18n::tr("chat.aware.reason.config"),
        AwarenessDisableReason::SessionOff => crate::i18n::tr("chat.aware.reason.session_off"),
        AwarenessDisableReason::OneShot => crate::i18n::tr("chat.aware.reason.oneshot"),
    }
}

/// Format a concise read-only operational status report for `/aware status`, active-turn inspection,
/// `--plain` mode, and disabled-mode `/aware`.
#[must_use]
pub fn format_awareness_status_report(
    enabled: bool,
    disable_reason: Option<AwarenessDisableReason>,
    view: Option<&AwarenessViewState>,
    now_ms: i64,
) -> String {
    if !enabled {
        let reason = disable_reason.map_or_else(
            || crate::i18n::tr("chat.aware.reason.session_off"),
            format_disable_reason,
        );
        return crate::i18n::tr_args("chat.aware.status_disabled", &[("reason", &reason)]);
    }

    let Some(view) = view else {
        return crate::i18n::tr("chat.aware.status_initializing");
    };

    let effective_daemon = view.effective_daemon_status(now_ms);
    let source = if view.local_fallback_active {
        "local_process"
    } else {
        "daemon_ws"
    };
    let endpoint = view.daemon_url.as_deref().unwrap_or("local_process");
    let mut channel_parts = Vec::with_capacity(view.channels.len());
    for env in &view.channels {
        if let RedactedOperationalState::Channel(ch) = &env.redacted_state {
            let evaluated = ch.clone().with_evaluated_freshness(now_ms);
            let label = evaluated.account_label.as_deref().map_or_else(
                || sanitize_awareness_text(evaluated.channel.as_ref()),
                |acc| {
                    format!(
                        "{}:{}",
                        sanitize_awareness_text(evaluated.channel.as_ref()),
                        sanitize_awareness_text(acc)
                    )
                },
            );
            let state_word = match evaluated.state {
                ChannelConnectionState::Connected => "connected",
                ChannelConnectionState::Connecting => "connecting",
                ChannelConnectionState::Reconnecting => "reconnecting",
                ChannelConnectionState::Degraded => "degraded",
                ChannelConnectionState::Disconnected => "disconnected",
                ChannelConnectionState::Disabled => "disabled",
                ChannelConnectionState::Unconfigured => "unconfigured",
                ChannelConnectionState::Unknown => "unknown",
                ChannelConnectionState::Stale => "stale",
            };
            channel_parts.push(format!("{label}={state_word}"));
        }
    }
    let channels_summary = if channel_parts.is_empty() {
        "none".to_string()
    } else {
        channel_parts.join(", ")
    };

    format!(
        "Instance awareness (read-only, separate from current chat):\n  daemon: {} (source={source}, endpoint={endpoint})\n  channels ({}): {channels_summary}\n  active flows: {} | active workers: {} | schedules: {} | providers: {} | recent outcomes: {}",
        effective_daemon.badge_token(),
        view.channels.len(),
        view.active_flows.len(),
        view.active_workers.len(),
        view.schedules.len(),
        view.providers.len(),
        view.recent_history.len()
    )
}

/// Capture an immediate read-only `local_process` [`AwarenessViewState`] from [`crate::observability::awareness::AwarenessHub::global`].
#[must_use]
pub fn local_process_awareness_snapshot(
    workspace_id: impl Into<std::sync::Arc<str>>,
    now_ms: i64,
) -> std::sync::Arc<AwarenessViewState> {
    let mut model = crate::chat::awareness_client::AwarenessLiveModel::new(false);
    let scope = crate::observability::awareness::AwarenessCallerScope::tier1_owner(workspace_id, "local_process");
    model.mark_daemon_unreachable(
        DaemonConnectionStatus::OfflineLocal,
        None,
        crate::observability::awareness::AwarenessHub::global().snapshot(&scope),
        now_ms,
    );
    model.snapshot_view()
}

const fn channel_state_word(state: ChannelConnectionState) -> &'static str {
    match state {
        ChannelConnectionState::Connected => "connected",
        ChannelConnectionState::Connecting => "connecting",
        ChannelConnectionState::Reconnecting => "reconnecting",
        ChannelConnectionState::Degraded => "degraded",
        ChannelConnectionState::Disconnected => "disconnected",
        ChannelConnectionState::Disabled => "disabled",
        ChannelConnectionState::Unconfigured => "unconfigured",
        ChannelConnectionState::Unknown => "unknown",
        ChannelConnectionState::Stale => "stale",
    }
}

/// Format the `[Instance Real-Time Status]` body lines for `/status` in `locale`,
/// including the compact ribbon overview (`daemon:live · RF:... · Console:ready · Flows:N active · Cron/Xin:ok`).
#[must_use]
pub fn format_awareness_section_for_status_in(
    enabled: bool,
    disable_reason: Option<AwarenessDisableReason>,
    view: Option<&AwarenessViewState>,
    now_ms: i64,
    locale: LocaleId,
) -> String {
    if !enabled || view.is_some_and(|v| !v.enabled) {
        let reason_key = match disable_reason {
            Some(AwarenessDisableReason::EnvOverride) => "chat.aware.reason.env",
            Some(AwarenessDisableReason::ConfigDisabled) => "chat.aware.reason.config",
            Some(AwarenessDisableReason::OneShot) => "chat.aware.reason.oneshot",
            Some(AwarenessDisableReason::SessionOff) | None => "chat.aware.reason.session_off",
        };
        let reason = catalog::lookup(locale, reason_key);
        return format!(
            "  {}",
            catalog::lookup_args(locale, "chat.aware.status_disabled", &[("reason", &reason)])
        );
    }
    let Some(view) = view else {
        return format!("  {}", catalog::lookup(locale, "chat.aware.status_initializing"));
    };

    let effective_daemon = view.effective_daemon_status(now_ms);
    let age_s = view
        .last_daemon_contact_ms
        .map_or(0, |last| now_ms.saturating_sub(last).max(0) / 1_000);
    let daemon_seg = match effective_daemon {
        DaemonConnectionStatus::Live => "daemon:live".to_string(),
        DaemonConnectionStatus::Stale if age_s > 0 => format!("daemon:stale({age_s}s)"),
        DaemonConnectionStatus::Stale => "daemon:stale".to_string(),
        DaemonConnectionStatus::Resyncing => "daemon:resyncing".to_string(),
        DaemonConnectionStatus::Disconnected => "daemon:disconnected".to_string(),
        DaemonConnectionStatus::OfflineLocal => "daemon:offline(local)".to_string(),
    };
    let evaluated: Vec<ChannelStateSnapshot> = view
        .channels
        .iter()
        .filter_map(|env| match &env.redacted_state {
            RedactedOperationalState::Channel(ch) => Some(ch.clone().with_evaluated_freshness(now_ms)),
            _ => None,
        })
        .collect();
    let mut segs = vec![daemon_seg];
    let rf: Vec<&ChannelStateSnapshot> = evaluated.iter().filter(|c| c.channel.as_ref() == "ramflux").collect();
    if !rf.is_empty() {
        let deg = rf
            .iter()
            .filter(|c| {
                matches!(
                    c.state,
                    ChannelConnectionState::Degraded | ChannelConnectionState::Disconnected
                )
            })
            .count();
        let stale = rf.iter().filter(|c| c.state == ChannelConnectionState::Stale).count();
        let reconn = rf
            .iter()
            .filter(|c| {
                matches!(
                    c.state,
                    ChannelConnectionState::Reconnecting | ChannelConnectionState::Connecting
                )
            })
            .count();
        let conn = rf
            .iter()
            .filter(|c| c.state == ChannelConnectionState::Connected)
            .count();
        segs.push(if deg > 0 {
            let w = if rf.iter().any(|c| c.state == ChannelConnectionState::Degraded) {
                "degraded"
            } else {
                "disconnected"
            };
            format!("RF:{w}({deg}/{})", rf.len())
        } else if stale > 0 {
            format!("RF:stale({stale})")
        } else if reconn > 0 {
            format!("RF:reconnecting({reconn})")
        } else if conn > 0 {
            format!("RF:connected({conn})")
        } else {
            let first = rf.first().map_or(ChannelConnectionState::Unknown, |c| c.state);
            format!("RF:{}", channel_state_word(first))
        });
    }
    if let Some(console) = evaluated.iter().find(|c| c.channel.as_ref() == "web_console") {
        let tag = if console.state == ChannelConnectionState::Connected {
            "ready"
        } else {
            channel_state_word(console.state)
        };
        segs.push(format!("Console:{tag}"));
    }
    segs.push(format!("Flows:{} active", view.active_flows.len()));

    let (mut sched_running, mut sched_failed) = (0usize, 0usize);
    for env in &view.schedules {
        if let RedactedOperationalState::Schedule(s) = &env.redacted_state {
            if matches!(s.status, ScheduleRunStatus::Running | ScheduleRunStatus::Claimed) {
                sched_running = sched_running.saturating_add(1);
            }
            if s.status == ScheduleRunStatus::Failed || s.error_code.is_some() {
                sched_failed = sched_failed.saturating_add(1);
            }
        }
    }
    segs.push(if sched_failed > 0 {
        "Cron/Xin:degraded".to_string()
    } else if sched_running > 0 {
        format!("Cron/Xin:running({sched_running})")
    } else {
        "Cron/Xin:ok".to_string()
    });

    let mut degraded_providers = Vec::new();
    for env in &view.providers {
        if let RedactedOperationalState::Provider(p) = &env.redacted_state
            && (!p.available || p.rate_limited || p.circuit_state != CircuitBreakerState::Closed)
        {
            let prov = sanitize_awareness_text(&p.provider);
            let reason = if p.circuit_state == CircuitBreakerState::Open {
                "circuit-open"
            } else if p.rate_limited {
                "rate-limited"
            } else {
                "degraded"
            };
            if degraded_providers.is_empty() {
                segs.push(format!("Provider:{prov}:{reason}"));
            }
            degraded_providers.push(format!("{prov}={reason}"));
        }
    }

    let channels_detail = if evaluated.is_empty() {
        catalog::lookup(locale, "chat.aware.none")
    } else {
        evaluated
            .iter()
            .map(|ch| {
                let ch_name = sanitize_awareness_text(ch.channel.as_ref());
                let label = match ch.account_label.as_deref() {
                    Some(acc) => format!("{ch_name}:{}", sanitize_awareness_text(acc)),
                    None => ch_name,
                };
                format!("{label}={}", channel_state_word(ch.state))
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let providers_detail = if degraded_providers.is_empty() {
        view.providers.len().to_string()
    } else {
        format!("{} ({})", view.providers.len(), degraded_providers.join(", "))
    };
    let source = if view.local_fallback_active {
        "local_process"
    } else {
        "daemon_ws"
    };
    let endpoint = view.daemon_url.as_deref().map_or_else(
        || "local_process".to_string(),
        |url| sanitize_awareness_text(crate::providers::redact_endpoint_userinfo(url).as_ref()),
    );
    let ribbon_state = if view.should_show_ribbon() {
        "pinned (/aware off to hide)"
    } else {
        "hidden (/aware on to pin, Alt+A drawer)"
    };
    let overview = segs.join(" \u{00B7} ");
    let ch_count = view.channels.len().to_string();
    let flows = view.active_flows.len().to_string();
    let workers = view.active_workers.len().to_string();
    let schedules = view.schedules.len().to_string();
    let outcomes = view.recent_history.len().to_string();
    catalog::lookup_args(
        locale,
        "chat.cmd.status_instance_live",
        &[
            ("overview", &overview),
            ("daemon", effective_daemon.badge_token()),
            ("source", source),
            ("endpoint", &endpoint),
            ("ribbon", ribbon_state),
            ("channel_count", &ch_count),
            ("channels", &channels_detail),
            ("flows", &flows),
            ("workers", &workers),
            ("schedules", &schedules),
            ("providers", &providers_detail),
            ("outcomes", &outcomes),
        ],
    )
}

#[cfg(test)]
pub(crate) fn sample_live_awareness_view_for_tests(now_ms: i64) -> std::sync::Arc<AwarenessViewState> {
    use crate::chat::awareness_client::AwarenessLiveModel;
    use crate::observability::awareness::{
        AckStatus, AwarenessCallerScope, AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, FlowDirection,
        MessageFlowSnapshot, MessageFlowStage, ResyncReason, ServerAwarenessFrame,
    };
    use std::sync::Arc;

    let hub = AwarenessHub::new();
    let caller = AwarenessCallerScope::tier1_owner("ws-st", "owner-st");
    let scope = AwarenessEntityScope::for_owner("ws-st", "owner-st");
    hub.publish(AwarenessPublishInput::new(
        "ramflux",
        "channel:ramflux:acc1",
        scope.clone(),
        RedactedOperationalState::Channel(ChannelStateSnapshot {
            channel: Arc::from("ramflux"),
            account_label: Some(Arc::from("acc1")),
            bound_agent: Some(Arc::from("main")),
            state: ChannelConnectionState::Connected,
            source: Arc::from("ramflux_bridge"),
            observed_at_ms: now_ms,
            freshness_ttl_ms: 15_000,
            delivery_ack_supported: true,
            recipient_read_supported: false,
            last_ok_at_ms: Some(now_ms),
            last_inbound_ms_ago: None,
            last_outbound_ms_ago: None,
            outbox_pending: Some(0),
            in_flight_turns: 1,
            restart_count: 0,
            detail: None,
        }),
    ));
    hub.publish(AwarenessPublishInput::new(
        "gateway",
        "channel:web_console",
        scope.clone(),
        RedactedOperationalState::Channel(ChannelStateSnapshot {
            channel: Arc::from("web_console"),
            account_label: None,
            bound_agent: None,
            state: ChannelConnectionState::Connected,
            source: Arc::from("gateway_ws"),
            observed_at_ms: now_ms,
            freshness_ttl_ms: 30_000,
            delivery_ack_supported: true,
            recipient_read_supported: false,
            last_ok_at_ms: Some(now_ms),
            last_inbound_ms_ago: None,
            last_outbound_ms_ago: None,
            outbox_pending: None,
            in_flight_turns: 0,
            restart_count: 0,
            detail: None,
        }),
    ));
    hub.publish(AwarenessPublishInput::new(
        "ramflux",
        "flow:f1",
        scope,
        RedactedOperationalState::MessageFlow(MessageFlowSnapshot {
            channel: Arc::from("ramflux"),
            direction: FlowDirection::Inbound,
            stage: MessageFlowStage::Processing,
            peer_fingerprint: Arc::from("peer-1"),
            transport_ack: AckStatus::Accepted,
            recipient_read: AckStatus::Unknown,
            payload_bytes: Some(64),
            latency_ms: None,
            retry_count: 0,
            error_code: None,
        }),
    ));
    let snap = hub.snapshot(&caller);
    let mut model = AwarenessLiveModel::new(false);
    let _ = model.apply_server_frame(
        ServerAwarenessFrame::ResyncSnapshot {
            resync_reason: ResyncReason::Initial,
            stream_generation: snap.stream_generation,
            watermark_hub_seq: snap.watermark_hub_seq,
            cursor: snap.cursor.clone(),
            snapshot: Box::new(snap),
        },
        "http://op:topsecret@127.0.0.1:42800",
        now_ms,
    );
    model.snapshot_view()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_aware_command_variants() {
        assert_eq!(
            parse_aware_slash_command("/aware"),
            Some(AwareSlashCommand::OpenOrStatus)
        );
        assert_eq!(
            parse_aware_slash_command("  /aware   status "),
            Some(AwareSlashCommand::Status)
        );
        assert_eq!(parse_aware_slash_command("/aware on"), Some(AwareSlashCommand::On));
        assert_eq!(parse_aware_slash_command("/aware OFF"), Some(AwareSlashCommand::Off));
        assert_eq!(
            parse_aware_slash_command("/aware unknown"),
            Some(AwareSlashCommand::Invalid)
        );
        assert_eq!(parse_aware_slash_command("/awareness"), None);
        assert!(is_read_only_aware_command("/aware"));
        assert!(is_read_only_aware_command("/aware status"));
        assert!(!is_read_only_aware_command("/aware off"));
    }
}
