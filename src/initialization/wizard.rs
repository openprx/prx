#![allow(clippy::print_stdout, clippy::print_stderr)]

#[cfg(test)]
use crate::auth::profiles::AuthProfilesStore;
use crate::config::init::Spec;
use crate::config::schema::{
    DingTalkConfig, IrcConfig, LarkReceiveMode, LinqConfig, QQConfig, StreamMode, WhatsAppConfig,
};
use crate::config::{
    ChannelsConfig, ComposioConfig, Config, DiscordConfig, IMessageConfig, LarkConfig, MemoryConfig,
    MemoryEventsConfig, MemorySemanticConfig, SecretsConfig, SlackConfig, TelegramConfig, WebhookConfig,
};
use crate::memory::{default_memory_backend_key, memory_backend_profile, selectable_memory_backends};
#[cfg(test)]
use crate::providers::catalog::discovery::{self, DiscoveredModel};
use crate::providers::{
    is_glm_alias, is_glm_cn_alias, is_minimax_alias, is_moonshot_alias, is_qianfan_alias, is_qwen_alias, is_zai_alias,
    is_zai_cn_alias,
};
use anyhow::{Context, Result};
use console::style;
use serde_json::Value;
use stage::{Confirm, Input, Password, Select};
#[cfg(test)]
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

// ── Project context collected during wizard ──────────────────────

pub use crate::identity::scaffold::ProjectContext;

const fn has_launchable_channels(channels: &ChannelsConfig) -> bool {
    let ChannelsConfig {
        cli: _,     // `cli` is always available and does not require channel server startup
        webhook: _, // webhook traffic is handled by gateway, not `prx channel start`
        telegram,
        discord,
        slack,
        mattermost,
        imessage,
        signal,
        whatsapp,
        email,
        irc,
        lark,
        dingtalk,
        linq,
        qq,
        ramflux,
        ..
    } = channels;

    telegram.is_some()
        || discord.is_some()
        || slack.is_some()
        || mattermost.is_some()
        || imessage.is_some()
        || signal.is_some()
        || whatsapp.is_some()
        || email.is_some()
        || irc.is_some()
        || lark.is_some()
        || dingtalk.is_some()
        || linq.is_some()
        || qq.is_some()
        || ramflux.is_some()
}

// ── Main wizard entry point ──────────────────────────────────────

pub async fn run_wizard(config_dir: Option<&str>, spec: Spec, force: bool) -> Result<(Config, bool)> {
    if let Some(dir) = config_dir {
        crate::ui_theme::init_for_state_dir(Path::new(dir));
        crate::i18n::init_for_state_dir(Path::new(dir));
    }
    stage::play_awakening(None);

    stage::print_step_key(1, 9, "init.step.workspace");
    let (workspace_dir, config_path) = setup_workspace(config_dir).await?;
    let state_dir = config_path
        .parent()
        .with_context(|| crate::i18n::tr("init.error.config_no_parent"))?;
    stage::record_telemetry_key("init.telemetry.core", state_dir.display().to_string());

    stage::print_step_key(2, 9, "init.step.provider");
    let (provider, api_key, model, provider_api_url) = setup_provider(&workspace_dir, state_dir).await?;
    let model_settings = choose_model_level(&provider, &model)?;
    stage::record_telemetry_key(
        "init.telemetry.link",
        crate::providers::redact_endpoint_userinfo(&provider),
    );
    stage::record_telemetry_key("init.telemetry.model", model.trim().to_string());

    stage::print_step_key(3, 9, "init.step.channels");
    let channels_config = setup_channels()?;

    stage::print_step_key(4, 9, "init.step.tunnel");
    let tunnel_config = setup_tunnel()?;
    if !tunnel_config.provider.is_empty() && tunnel_config.provider != "none" {
        stage::record_telemetry_key("init.telemetry.tunnel", tunnel_config.provider.clone());
    }

    stage::print_step_key(5, 9, "init.step.tool_mode");
    let (composio_config, secrets_config) = setup_tool_mode()?;

    stage::print_step_key(6, 9, "init.step.memory");
    let memory_config = setup_memory()?;
    stage::record_telemetry_key("init.telemetry.memory", memory_config.backend.clone());

    stage::print_step_key(7, 9, "init.step.project_context");
    let project_ctx = setup_project_context()?;
    stage::record_telemetry_key("init.telemetry.guardian", project_ctx.user_name.clone());

    stage::print_step_key(8, 9, "init.step.decision_plane");
    let decision = setup_decision_plane()?;

    stage::print_step_key(9, 9, "init.step.synthesis");

    let customize = |config: &mut Config| -> Result<()> {
        if !api_key.trim().is_empty() {
            config.api_key = Some(api_key.clone());
        } else if config.default_provider.as_deref() != Some(provider.as_str()) {
            config.api_key = None;
        }
        config.default_provider = Some(provider.clone());
        config.default_model = Some(model.trim().to_string());
        config.api_url = provider_api_url.clone();
        config.model_settings.extend(model_settings.clone());
        config.channels_config = channels_config.clone();
        config.tunnel = tunnel_config.clone();
        config.composio = composio_config.clone();
        config.secrets = secrets_config.clone();
        config.memory = memory_config.clone();
        check_onboarding_selection(config, &provider, model.trim())
    };
    if let Some((decision, secret)) = &decision {
        if secret.is_some() {
            decision.ensure_hosted_credential_free(&config_path)?;
        }
    }
    let target = config_path
        .parent()
        .with_context(|| crate::i18n::tr("init.error.config_no_parent"))?;
    let pulse_label = crate::i18n::tr("init.synthesis.pulse");
    let report = stage::run_with_pulse(
        &pulse_label,
        spec.generate_customized(target, force, Some(&customize), Some(&project_ctx)),
    )
    .await?;
    report.into_result()?;
    stage::play_synthesis_ignition();
    let mut config = Config::load_from_path(&config_path, workspace_dir.clone())?;
    if let Some((decision, secret)) = decision {
        match secret {
            Some(secret) => {
                let notice = decision
                    .apply_hosted(config.clone(), secret)
                    .await
                    .with_context(|| crate::i18n::tr("init.error.decision_setup_failed"))?;
                if !notice.trim().is_empty() {
                    stage::print_stage_line(notice.trim());
                }
            }
            None => {
                decision
                    .apply(config.clone())
                    .await
                    .with_context(|| crate::i18n::tr("init.error.decision_setup_failed"))?;
            }
        }
        config = Config::load_from_path(&config_path, workspace_dir.clone())?;
        let status = crate::decision_engine::status::snapshot(&config);
        let decision_state = if status.enabled {
            crate::i18n::tr("init.status.active")
        } else {
            crate::i18n::tr("init.status.standby")
        };
        stage::record_telemetry_key(
            "init.telemetry.decision",
            format!("{decision_state} ({})", status.backend_kind),
        );
    }
    let _ = crate::ui_theme::save_to_state_dir(state_dir, crate::ui_theme::active_theme());
    let _ = crate::i18n::save_current_to_state_dir(state_dir);
    persist_workspace_selection(&config_path)
        .await
        .with_context(|| crate::i18n::tr("init.error.active_workspace_update_failed"))?;

    // ── Final summary ────────────────────────────────────────────
    print_summary(&config);

    // ── Offer to launch channels immediately ─────────────────────
    let has_channels = has_launchable_channels(&config.channels_config);
    let mut autostart = false;

    if has_channels {
        let launch: bool = Confirm::new()
            .with_prompt_key("init.channels.launch_prompt")
            .default(true)
            .interact()?;

        if launch {
            stage::print_ok(&crate::i18n::tr("init.channels.engaging"));
            autostart = true;
        }
    }

    Ok((config, autostart))
}

/// Interactive repair flow: rerun channel setup only without redoing full onboarding.
pub async fn run_channels_repair_wizard(config_dir: Option<&str>) -> Result<(Config, bool)> {
    if let Some(dir) = config_dir {
        crate::ui_theme::init_for_state_dir(Path::new(dir));
        crate::i18n::init_for_state_dir(Path::new(dir));
    }
    let repair_subtitle = crate::i18n::tr("init.awakening.channels_repair");
    stage::play_awakening(Some(&repair_subtitle));

    let target = crate::config::resolve_init_target_dir(None, config_dir).await?;
    anyhow::ensure!(
        target.join("config.toml").is_file(),
        "{}",
        crate::i18n::tr("init.error.channels_repair_missing_config")
    );
    let workspace_dir = crate::config::init_workspace_dir(&target).await?;
    let mut config = Config::load_from_path(&target.join("config.toml"), workspace_dir)?;
    stage::record_telemetry_key("init.telemetry.core", target.display().to_string());

    stage::print_step_key(1, 1, "init.step.channels");
    config.channels_config = setup_channels()?;

    persistence::persist_onboarding_config(&config, true).await?;
    let _ = crate::ui_theme::save_to_state_dir(&target, crate::ui_theme::active_theme());
    let _ = crate::i18n::save_current_to_state_dir(&target);
    persist_workspace_selection(&config.config_path).await?;

    let config_path_text = config.config_path.display().to_string();
    stage::print_ok(&crate::i18n::tr_args(
        "init.channels.config_saved",
        &[("path", &config_path_text)],
    ));

    let has_channels = has_launchable_channels(&config.channels_config);
    let mut autostart = false;

    if has_channels {
        let launch: bool = Confirm::new()
            .with_prompt_key("init.channels.launch_prompt")
            .default(true)
            .interact()?;

        if launch {
            stage::print_ok(&crate::i18n::tr("init.channels.engaging"));
            autostart = true;
        }
    }

    Ok((config, autostart))
}
mod quick;
pub use quick::*;

pub(crate) use crate::providers::model_discovery::*;

mod workspace;
pub use workspace::*;

mod provider;
use provider::{choose_model_level, credential_setup_hint, provider_supports_keyless_local_usage, setup_provider};
#[cfg(test)]
use provider::{keyless_provider_hint, quick_summary_provider_line, selected_provider_line, setup_provider_line};

mod preferences;
use preferences::{setup_decision_plane, setup_memory, setup_project_context, setup_tool_mode};

mod channels;
use channels::setup_channels;

mod tunnel;
use tunnel::setup_tunnel;

mod stage;

mod summary;
use summary::{print_bullet, print_summary};

mod persistence;
#[cfg(test)]
use persistence::persist_onboarding_config;

#[cfg(test)]
mod tests;
