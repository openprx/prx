#![allow(clippy::print_stdout, clippy::print_stderr)]

#[cfg(test)]
use crate::auth::profiles::AuthProfilesStore;
#[cfg(test)]
use crate::providers::catalog::discovery::{self, DiscoveredModel};
use crate::{
    config::{
        ChannelsConfig, ComposioConfig, Config, DiscordConfig, IMessageConfig, LarkConfig, MemoryConfig,
        MemoryEventsConfig, MemorySemanticConfig, SecretsConfig, SlackConfig, TelegramConfig, WebhookConfig,
        init::Spec,
        schema::{DingTalkConfig, IrcConfig, LarkReceiveMode, LinqConfig, QQConfig, StreamMode, WhatsAppConfig},
    },
    memory::{default_memory_backend_key, memory_backend_profile, selectable_memory_backends},
    providers::{
        is_glm_alias, is_glm_cn_alias, is_minimax_alias, is_moonshot_alias, is_qianfan_alias, is_qwen_alias,
        is_zai_alias, is_zai_cn_alias, redact_endpoint_userinfo,
    },
};
use anyhow::{Context, Result};
use console::style;
use serde_json::Value;
use stage::{Confirm, Input, Password, Select};
#[cfg(test)]
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use crate::identity::scaffold::ProjectContext;

fn has_launchable_channels(cfg: &ChannelsConfig) -> bool {
    // `cli` runs interactively and `webhook` rides on the HTTP gateway rather than `prx channel start`.
    [
        cfg.telegram.is_some(),
        cfg.discord.is_some(),
        cfg.slack.is_some(),
        cfg.mattermost.is_some(),
        cfg.imessage.is_some(),
        cfg.signal.is_some(),
        cfg.whatsapp.is_some(),
        cfg.email.is_some(),
        cfg.irc.is_some(),
        cfg.lark.is_some(),
        cfg.dingtalk.is_some(),
        cfg.linq.is_some(),
        cfg.qq.is_some(),
        cfg.ramflux.is_some(),
    ]
    .into_iter()
    .any(std::convert::identity)
}

fn confirm_channel_autostart(cfg: &ChannelsConfig) -> Result<bool> {
    if !has_launchable_channels(cfg) {
        return Ok(false);
    }
    let dialog = Confirm::new().with_prompt_key("init.channels.launch_prompt");
    let default_yes = true;
    let start_now: bool = dialog.default(default_yes).interact()?;
    if start_now {
        stage::print_ok(&crate::i18n::tr("init.channels.engaging"));
    }
    Ok(start_now)
}

/// Interactive 9-stage first-run onboarding flow.
pub async fn run_wizard(config_dir: Option<&str>, spec: Spec, force: bool) -> Result<(Config, bool)> {
    run_wizard_with_activation(config_dir, spec, force, config_dir.is_none()).await
}

/// Interactive 9-stage first-run onboarding flow with explicit global active-marker control.
pub async fn run_wizard_with_activation(
    config_dir: Option<&str>,
    spec: Spec,
    force: bool,
    persist_active_marker: bool,
) -> Result<(Config, bool)> {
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
    stage::record_telemetry_key("init.telemetry.link", redact_endpoint_userinfo(&provider));
    stage::record_telemetry_key("init.telemetry.model", model.trim().to_string());

    stage::print_step_key(3, 9, "init.step.channels");
    let selected_channels = setup_channels()?;

    stage::print_step_key(4, 9, "init.step.tunnel");
    let selected_tunnel = setup_tunnel()?;
    if !selected_tunnel.provider.is_empty() && selected_tunnel.provider != "none" {
        stage::record_telemetry_key("init.telemetry.tunnel", selected_tunnel.provider.clone());
    }

    stage::print_step_key(5, 9, "init.step.tool_mode");
    let (selected_composio, selected_secrets) = setup_tool_mode()?;

    stage::print_step_key(6, 9, "init.step.memory");
    let selected_memory = setup_memory()?;
    stage::record_telemetry_key("init.telemetry.memory", selected_memory.backend.clone());

    stage::print_step_key(7, 9, "init.step.project_context");
    let scaffold_ctx = setup_project_context()?;
    stage::record_telemetry_key("init.telemetry.guardian", scaffold_ctx.user_name.clone());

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
        config.channels_config = selected_channels.clone();
        config.tunnel = selected_tunnel.clone();
        config.composio = selected_composio.clone();
        config.secrets = selected_secrets.clone();
        config.memory = selected_memory.clone();
        check_onboarding_selection(config, &provider, model.trim())
    };
    if let Some((decision, secret)) = &decision
        && secret.is_some()
    {
        decision.ensure_hosted_credential_free(&config_path)?;
    }
    let target = config_path
        .parent()
        .with_context(|| crate::i18n::tr("init.error.config_no_parent"))?;
    let pulse_label = crate::i18n::tr("init.synthesis.pulse");
    let report = stage::run_with_pulse(
        &pulse_label,
        spec.generate_customized(target, force, Some(&customize), Some(&scaffold_ctx)),
    )
    .await?;
    report.into_result()?;
    stage::play_synthesis_ignition();
    let mut loaded_cfg = Config::load_from_path(&config_path, workspace_dir.clone())?;
    if let Some((decision, secret)) = decision {
        match secret {
            Some(secret) => {
                let notice = decision
                    .apply_hosted(loaded_cfg.clone(), secret)
                    .await
                    .with_context(|| crate::i18n::tr("init.error.decision_setup_failed"))?;
                if !notice.trim().is_empty() {
                    stage::print_stage_line(notice.trim());
                }
            }
            None => {
                decision
                    .apply(loaded_cfg.clone())
                    .await
                    .with_context(|| crate::i18n::tr("init.error.decision_setup_failed"))?;
            }
        }
        loaded_cfg = Config::load_from_path(&config_path, workspace_dir.clone())?;
        let status = crate::decision_engine::status::snapshot(&loaded_cfg);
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
    maybe_persist_workspace_selection(&config_path, persist_active_marker)
        .await
        .with_context(|| crate::i18n::tr("init.error.active_workspace_update_failed"))?;

    summary::print_summary(&loaded_cfg);
    let autostart = confirm_channel_autostart(&loaded_cfg.channels_config)?;
    Ok((loaded_cfg, autostart))
}

/// Focused channel-configuration repair flow that preserves existing workspace and provider settings.
pub async fn run_channels_repair_wizard(config_dir: Option<&str>) -> Result<(Config, bool)> {
    run_channels_repair_wizard_with_activation(config_dir, config_dir.is_none()).await
}

/// Focused channel-configuration repair flow with explicit global active-marker control.
pub async fn run_channels_repair_wizard_with_activation(
    config_dir: Option<&str>,
    persist_active_marker: bool,
) -> Result<(Config, bool)> {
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
    let mut active_cfg = Config::load_from_path(&target.join("config.toml"), workspace_dir)?;
    stage::record_telemetry_key("init.telemetry.core", target.display().to_string());

    stage::print_step_key(1, 1, "init.step.channels");
    let updated_channels = setup_channels()?;
    active_cfg.channels_config = updated_channels;

    persistence::persist_onboarding_config(&active_cfg, true).await?;
    let _ = crate::ui_theme::save_to_state_dir(&target, crate::ui_theme::active_theme());
    let _ = crate::i18n::save_current_to_state_dir(&target);
    let active_cfg_path = active_cfg.config_path.clone();
    maybe_persist_workspace_selection(&active_cfg_path, persist_active_marker)
        .await
        .with_context(|| crate::i18n::tr("init.error.active_workspace_update_failed"))?;

    let config_path_text = active_cfg.config_path.display().to_string();
    stage::print_ok(&crate::i18n::tr_args(
        "init.channels.config_saved",
        &[("path", &config_path_text)],
    ));

    let autostart = confirm_channel_autostart(&active_cfg.channels_config)?;
    Ok((active_cfg, autostart))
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
use summary::print_bullet;

mod persistence;
#[cfg(test)]
use persistence::persist_onboarding_config;

#[cfg(test)]
mod tests;
