//! `/aware [status|on|off]` slash-command parser and concise status formatter (`PRX-REQ-AWARE-01`).

use super::CommandArgCandidate;
use crate::chat::awareness_client::{AwarenessDisableReason, AwarenessViewState};
use crate::observability::awareness::{ChannelConnectionState, RedactedOperationalState, sanitize_awareness_text};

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
