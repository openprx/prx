use super::{
    Config, credential_setup_hint, has_launchable_channels, provider_supports_keyless_local_usage, stage, style,
};

// ── Step helpers (routed through centered animated stage) ────────

pub(super) fn print_bullet(text: &str) {
    stage::print_bullet(text);
}

fn openai_codex_saved(config: &Config) -> bool {
    let auth = crate::auth::AuthService::from_config(config);
    auth.get_profile("openai-codex", None)
        .ok()
        .flatten()
        .is_some_and(|profile| {
            profile.kind == crate::auth::profiles::AuthProfileKind::OAuth
                && profile
                    .token_set
                    .as_ref()
                    .is_some_and(|tokens| !tokens.access_token.trim().is_empty())
        })
}

fn xai_subscription_saved(config: &Config) -> bool {
    let auth = crate::auth::AuthService::from_config(config);
    auth.get_profile("xai", None).ok().flatten().is_some_and(|profile| {
        profile.kind == crate::auth::profiles::AuthProfileKind::OAuth
            && profile.token_set.as_ref().is_some_and(|tokens| {
                tokens
                    .refresh_token
                    .as_deref()
                    .is_some_and(|token| !token.trim().is_empty())
            })
    })
}

// ── Final summary ────────────────────────────────────────────────

#[allow(clippy::too_many_lines)]
pub(super) fn print_summary(config: &Config) {
    let has_channels = has_launchable_channels(&config.channels_config);
    let provider = crate::providers::selection::default_provider(config);
    let redacted_provider = crate::providers::redact_endpoint_userinfo(provider);

    let mut channels: Vec<&str> = vec!["CLI"];
    if config.channels_config.telegram.is_some() {
        channels.push("Telegram");
    }
    if config.channels_config.discord.is_some() {
        channels.push("Discord");
    }
    if config.channels_config.slack.is_some() {
        channels.push("Slack");
    }
    if config.channels_config.imessage.is_some() {
        channels.push("iMessage");
    }
    if config.channels_config.email.is_some() {
        channels.push("Email");
    }
    if config.channels_config.webhook.is_some() {
        channels.push("Webhook");
    }
    if config.channels_config.lark.is_some() {
        channels.push("Lark");
    }

    let auth_state = if provider == "openai-codex" {
        if openai_codex_saved(config) {
            crate::i18n::tr("init.summary.auth.codex_saved")
        } else {
            crate::i18n::tr("init.summary.auth.codex_pending")
        }
    } else if matches!(provider, "xai" | "grok") && xai_subscription_saved(config) {
        crate::i18n::tr("init.summary.auth.xai_saved")
    } else if config.api_key.is_some() {
        crate::i18n::tr("init.summary.auth.configured")
    } else if provider_supports_keyless_local_usage(provider) {
        crate::i18n::tr("init.summary.auth.local_keyless")
    } else {
        crate::i18n::tr("init.summary.auth.not_set")
    };

    let tunnel_state = if config.tunnel.provider == "none" || config.tunnel.provider.is_empty() {
        crate::i18n::tr("init.summary.tunnel.local_only")
    } else {
        config.tunnel.provider.clone()
    };

    let auto_save_label = if config.memory.auto_save {
        crate::i18n::tr("init.common.on")
    } else {
        crate::i18n::tr("init.common.off")
    };
    let rows: Vec<(String, String)> = vec![
        (
            crate::i18n::tr("init.summary.row.config"),
            config.config_path.display().to_string(),
        ),
        (
            crate::i18n::tr("init.summary.row.neural_link"),
            redacted_provider.into_owned(),
        ),
        (
            crate::i18n::tr("init.summary.row.model"),
            config
                .default_model
                .as_deref()
                .map_or_else(|| crate::i18n::tr("init.summary.model_default"), ToString::to_string),
        ),
        (crate::i18n::tr("init.summary.row.auth"), auth_state),
        (
            crate::i18n::tr("init.summary.row.autonomy"),
            format!("{:?}", config.autonomy.level),
        ),
        (
            crate::i18n::tr("init.summary.row.memory"),
            crate::i18n::tr_args(
                "init.summary.memory_value",
                &[("backend", &config.memory.backend), ("auto_save", &auto_save_label)],
            ),
        ),
        (
            crate::i18n::tr("init.summary.row.channels"),
            channels.join(&crate::i18n::tr("format.list")),
        ),
        (crate::i18n::tr("init.summary.row.tunnel"), tunnel_state),
        (
            crate::i18n::tr("init.summary.row.tool_matrix"),
            if config.composio.configured() {
                crate::i18n::tr("init.summary.tool_matrix.composio")
            } else {
                crate::i18n::tr("init.summary.tool_matrix.sovereign")
            },
        ),
        (
            crate::i18n::tr("init.summary.row.secrets"),
            if config.secrets.encrypt {
                crate::i18n::tr("init.summary.secrets.encrypted")
            } else {
                crate::i18n::tr("init.summary.secrets.plaintext")
            },
        ),
        (
            crate::i18n::tr("init.summary.row.gateway"),
            if config.gateway.require_pairing {
                crate::i18n::tr("init.summary.gateway.pairing_required")
            } else {
                crate::i18n::tr("init.summary.gateway.pairing_disabled")
            },
        ),
    ];

    let mut next_steps: Vec<String> = Vec::new();
    next_steps.push(format!(
        "{}",
        style(crate::i18n::tr("init.summary.next_protocols")).white().bold()
    ));
    let mut step = 1u8;

    if config.api_key.is_none() && !provider_supports_keyless_local_usage(provider) {
        if provider == "openai-codex" {
            if openai_codex_saved(config) {
                next_steps.push(format!(
                    "{} {}",
                    style(format!("{step:02}.")).color256(79).bold(),
                    crate::i18n::tr("init.summary.next.codex_linked")
                ));
            } else {
                next_steps.push(format!(
                    "{} {} {}",
                    style(format!("{step:02}.")).color256(79).bold(),
                    crate::i18n::tr("init.summary.next.codex_link"),
                    style("prx auth login --provider openai-codex").yellow()
                ));
            }
        } else if matches!(provider, "xai" | "grok") {
            if xai_subscription_saved(config) {
                next_steps.push(format!(
                    "{} {}",
                    style(format!("{step:02}.")).color256(79).bold(),
                    crate::i18n::tr("init.summary.next.grok_linked")
                ));
            } else {
                next_steps.push(format!(
                    "{} {} {}  |  {}",
                    style(format!("{step:02}.")).color256(79).bold(),
                    crate::i18n::tr("init.summary.next.grok_link"),
                    style("prx auth login --provider xai").yellow(),
                    style(credential_setup_hint(provider)).dim()
                ));
            }
        } else if provider == "anthropic" {
            next_steps.push(format!(
                "{} {} {}",
                style(format!("{step:02}.")).color256(79).bold(),
                crate::i18n::tr("init.summary.next.anthropic_auth"),
                style(credential_setup_hint(provider)).yellow()
            ));
        } else {
            next_steps.push(format!(
                "{} {} {}",
                style(format!("{step:02}.")).color256(79).bold(),
                crate::i18n::tr("init.summary.next.provider_key"),
                style(credential_setup_hint(provider)).yellow()
            ));
        }
        step += 1;
    }

    if has_channels {
        next_steps.push(format!(
            "{} {} {}",
            style(format!("{step:02}.")).color256(79).bold(),
            crate::i18n::tr("init.summary.engage_channels"),
            style("prx channel start").yellow()
        ));
        step += 1;
    }

    next_steps.push(format!(
        "{} {} {}",
        style(format!("{step:02}.")).color256(79).bold(),
        crate::i18n::tr("init.summary.enter_console"),
        style("prx chat").color256(79).bold()
    ));
    step += 1;

    next_steps.push(format!(
        "{} {} {}",
        style(format!("{step:02}.")).color256(79).bold(),
        crate::i18n::tr("init.summary.inspect_status"),
        style("prx status").dim()
    ));

    next_steps.push(String::new());
    next_steps.push(format!(
        "{} {}",
        style("[ok]").green().bold(),
        style(crate::i18n::tr("init.summary.core_online")).white().bold()
    ));

    stage::print_summary_box(&crate::i18n::tr("init.summary.title"), &rows, &next_steps);
}
