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
            "Sign in with ChatGPT (OAuth saved)".to_string()
        } else {
            "pending (`prx auth login --provider openai-codex`)".to_string()
        }
    } else if matches!(provider, "xai" | "grok") && xai_subscription_saved(config) {
        "Grok subscription (OAuth saved)".to_string()
    } else if config.api_key.is_some() {
        "configured".to_string()
    } else if provider_supports_keyless_local_usage(provider) {
        "local keyless".to_string()
    } else {
        "not set (configure via env or `prx auth`)".to_string()
    };

    let tunnel_state = if config.tunnel.provider == "none" || config.tunnel.provider.is_empty() {
        "local only".to_string()
    } else {
        config.tunnel.provider.clone()
    };

    let rows: Vec<(&str, String)> = vec![
        ("CONFIG", config.config_path.display().to_string()),
        ("NEURAL LINK", redacted_provider.into_owned()),
        (
            "MODEL",
            config.default_model.as_deref().unwrap_or("(default)").to_string(),
        ),
        ("AUTH", auth_state),
        ("AUTONOMY", format!("{:?}", config.autonomy.level)),
        (
            "MEMORY",
            format!(
                "{} (auto-save: {})",
                config.memory.backend,
                if config.memory.auto_save { "on" } else { "off" }
            ),
        ),
        ("CHANNELS", channels.join(", ")),
        ("TUNNEL", tunnel_state),
        (
            "TOOL MATRIX",
            if config.composio.configured() {
                "Composio OAuth active".to_string()
            } else {
                "sovereign (local)".to_string()
            },
        ),
        (
            "SECRETS",
            if config.secrets.encrypt {
                "encrypted vault".to_string()
            } else {
                "plaintext".to_string()
            },
        ),
        (
            "GATEWAY",
            if config.gateway.require_pairing {
                "pairing required".to_string()
            } else {
                "pairing disabled".to_string()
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
                    "{} OpenAI Codex (Sign in with ChatGPT) linked.",
                    style(format!("{step:02}.")).color256(79).bold()
                ));
            } else {
                next_steps.push(format!(
                    "{} Link OpenAI Codex: {}",
                    style(format!("{step:02}.")).color256(79).bold(),
                    style("prx auth login --provider openai-codex").yellow()
                ));
            }
        } else if matches!(provider, "xai" | "grok") {
            if xai_subscription_saved(config) {
                next_steps.push(format!(
                    "{} Grok subscription linked (`prx models` to switch model).",
                    style(format!("{step:02}.")).color256(79).bold()
                ));
            } else {
                next_steps.push(format!(
                    "{} Link Grok: {}  |  {}",
                    style(format!("{step:02}.")).color256(79).bold(),
                    style("prx auth login --provider xai").yellow(),
                    style(credential_setup_hint(provider)).dim()
                ));
            }
        } else if provider == "anthropic" {
            next_steps.push(format!(
                "{} Configure Anthropic auth: {}",
                style(format!("{step:02}.")).color256(79).bold(),
                style(credential_setup_hint(provider)).yellow()
            ));
        } else {
            next_steps.push(format!(
                "{} Configure provider key: {}",
                style(format!("{step:02}.")).color256(79).bold(),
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
