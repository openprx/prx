//! One CLI entry for preset generation, full setup and channel repair.
use crate::{Cli, Commands, manage_cli};
use anyhow::{Context, Result, bail};
use openprx::{channels, initialization};
use std::path::Path;

pub(crate) const fn should_persist_active_marker(activate: bool, dir: Option<&str>, config_dir: Option<&str>) -> bool {
    activate || (dir.is_none() && config_dir.is_none())
}

fn shell_quoted_path(path: &Path) -> String {
    let value = path.to_string_lossy();
    let plain = !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/' | b'@' | b'+' | b'=' | b',')
        });
    if plain {
        value.into_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

fn format_default_workspace_reset_command(default_dir: &Path) -> String {
    format!("prx init --dir {} --force --activate", shell_quoted_path(default_dir))
}

#[allow(clippy::print_stderr)]
fn emit_active_marker_init_notice(default_dir: &Path, marker_path: &Path, target_dir: &Path) {
    let reset_cmd = format_default_workspace_reset_command(default_dir);
    eprintln!(
        "Note: active workspace marker {} redirects `prx init` to {} (pass `--dir <DIR>` to target another directory, or `{reset_cmd}` to reset to the default workspace).",
        marker_path.display(),
        target_dir.display(),
    );
}

fn attach_marker_recovery_context<T>(
    result: Result<T>,
    redirect: Option<&(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf)>,
) -> Result<T> {
    match (result, redirect) {
        (Err(err), Some((default_dir, marker_path, target_dir))) => {
            let reset_cmd = format_default_workspace_reset_command(default_dir);
            Err(err.context(format!(
                "active workspace marker {} points to {} which failed initialization; remove {} or run `{reset_cmd}` to reset to the default directory (or pass `--dir <DIR>` to initialize a different target)",
                marker_path.display(),
                target_dir.display(),
                marker_path.display(),
            )))
        }
        (other, _) => other,
    }
}

pub(crate) async fn run(cli: &Cli) -> Result<()> {
    if let Commands::Init {
        spec,
        dir,
        activate,
        force,
        interactive,
        channels_only,
        api_key,
        from_stdin,
        from_env,
        provider,
        model,
        native_tools,
        no_native_tools,
        memory,
        decision_backend,
        decision_endpoint,
        decision_model,
        decision_enable,
        decision_credential_stdin,
    } = &cli.command
    {
        let marker_redirect =
            openprx::config::active_workspace_init_redirect(dir.as_deref(), cli.config_dir.as_deref()).await?;
        if let Some((default_dir, marker_path, redirected_dir)) = &marker_redirect {
            emit_active_marker_init_notice(default_dir, marker_path, redirected_dir);
        }
        let target = openprx::config::resolve_init_target_dir(dir.as_deref(), cli.config_dir.as_deref()).await?;
        let target_text = target
            .to_str()
            .with_context(|| openprx::i18n::tr("init.error.target_not_utf8"))?;
        let explicit = api_key.is_some()
            || *from_stdin
            || from_env.is_some()
            || provider.is_some()
            || model.is_some()
            || *native_tools
            || *no_native_tools
            || memory.is_some();
        anyhow::ensure!(
            !(*interactive && (*channels_only || explicit || decision_backend.is_some() || *decision_credential_stdin)),
            "{}",
            openprx::i18n::tr("init.error.interactive_conflict")
        );
        anyhow::ensure!(
            !(*channels_only
                && (explicit || spec.is_some() || *force || decision_backend.is_some() || *decision_credential_stdin)),
            "{}",
            openprx::i18n::tr("init.error.channels_only_args")
        );
        if *channels_only {
            anyhow::ensure!(
                target.join("config.toml").is_file(),
                "{}",
                openprx::i18n::tr("init.error.channels_repair_missing_config")
            );
        } else {
            anyhow::ensure!(
                *force || !target.join("config.toml").exists(),
                "{}",
                openprx::i18n::tr("init.error.config_exists")
            );
        }
        let spec = spec.unwrap_or(openprx::config::init::Spec::Minimal);
        let interactive = *interactive;
        // The decision flags use the one setup service (CDP-14); they are
        // quick-mode flags, like --provider.
        let decision = decision_backend.map(|kind| openprx::decision_engine_cli::DecisionSetup {
            kind: kind.into(),
            endpoint: decision_endpoint.clone(),
            model: decision_model.clone(),
            enable: *decision_enable,
        });
        if decision.is_some() && (interactive || *channels_only) {
            bail!("{}", openprx::i18n::tr("init.error.decision_backend_conflict"));
        }
        let hosted = decision
            .as_ref()
            .is_some_and(|decision| openprx::decision_engine_cli::hosted_owner(decision.kind).is_some());
        if hosted && !*decision_credential_stdin {
            bail!("{}", openprx::i18n::tr("init.error.decision_hosted_needs_credential"));
        }
        if *decision_credential_stdin && !hosted {
            bail!("{}", openprx::i18n::tr("init.error.decision_credential_hosted_only"));
        }
        let decision_secret = if *decision_credential_stdin {
            manage_cli::secret_from(true, None, &mut std::io::stdin(), &|name: &str| {
                std::env::var(name).ok()
            })?
            .map(openprx::config::manage::credentials::SecretString::new)
        } else {
            None
        };
        let channels_only = *channels_only;
        if channels_only && (*from_stdin || from_env.is_some()) {
            bail!("{}", openprx::i18n::tr("init.error.channels_only_secret_flags"));
        }
        let provider_secret = if *from_stdin {
            Some(crate::runtime::host_bootstrap::provider_key(&mut std::io::stdin())?)
        } else {
            None
        };
        let api_key = manage_cli::secret_from(false, from_env.as_deref(), &mut std::io::stdin(), &|name: &str| {
            std::env::var(name).ok()
        })?
        .or_else(|| api_key.clone());
        let provider = provider.clone();
        // A bring-your-own endpoint (`custom:<url>`, `anthropic-custom:<url>`)
        // has no catalog name, so no `cred-<name>` reference exists for it.
        // Its key belongs to the root connection, which the resolver releases
        // to the configured default provider and the encrypting save writes
        // as an encrypted slot. Staging it in the same init generation as the
        // files means a refused key leaves no half-written directory behind.
        let staged_stdin_key = provider_secret.is_some()
            && provider
                .as_deref()
                .is_some_and(crate::runtime::host_bootstrap::is_endpoint_provider);
        let (api_key, provider_secret) = match provider_secret {
            Some(secret) if staged_stdin_key => (Some((*secret).clone()), None),
            secret => (api_key, secret),
        };
        let model = model.clone();
        let memory = memory.clone();

        if interactive && channels_only {
            bail!("{}", openprx::i18n::tr("init.error.interactive_and_channels_only"));
        }
        if channels_only && (api_key.is_some() || provider.is_some() || model.is_some() || memory.is_some()) {
            bail!("{}", openprx::i18n::tr("init.error.channels_only_quick_flags"));
        }
        let should_persist_active_marker =
            should_persist_active_marker(*activate, dir.as_deref(), cli.config_dir.as_deref());
        let config_dir = Some(target_text);
        let autostart_config = if channels_only {
            let (config, autostart) = attach_marker_recovery_context(
                initialization::wizard::run_channels_repair_wizard_with_activation(
                    config_dir,
                    should_persist_active_marker,
                )
                .await,
                marker_redirect.as_ref(),
            )?;
            if autostart { Some(config) } else { None }
        } else if interactive {
            let (config, autostart) = attach_marker_recovery_context(
                initialization::wizard::run_wizard_with_activation(
                    config_dir,
                    spec,
                    *force,
                    should_persist_active_marker,
                )
                .await,
                marker_redirect.as_ref(),
            )?;
            if autostart { Some(config) } else { None }
        } else {
            // Checked before anything is written; applied to the written
            // configuration as its own transaction.
            if let Some(decision) = &decision {
                if hosted {
                    decision.check_hosted()?;
                    decision
                        .ensure_hosted_credential_free(&initialization::wizard::quick_setup_config_path(config_dir)?)?;
                    anyhow::ensure!(
                        decision_secret
                            .as_ref()
                            .is_some_and(|secret| !secret.expose().trim().is_empty()),
                        "{}",
                        openprx::i18n::tr("init.error.decision_credential_empty")
                    );
                } else {
                    decision.check()?;
                }
            }
            let config = if explicit {
                attach_marker_recovery_context(
                    initialization::wizard::run_quick_setup(
                        api_key.as_deref(),
                        provider.as_deref(),
                        model.as_deref(),
                        if *native_tools {
                            Some(true)
                        } else if *no_native_tools {
                            Some(false)
                        } else {
                            None
                        },
                        memory.as_deref(),
                        config_dir,
                        spec,
                        *force,
                        staged_stdin_key,
                    )
                    .await,
                    marker_redirect.as_ref(),
                )?
            } else {
                attach_marker_recovery_context(spec.generate(&target, *force).await, marker_redirect.as_ref())?;
                // Same resolution the runtime uses: the global flag, else the
                // environment. Only `init --dir` names the directory itself.
                let load_dir = if dir.is_some() {
                    config_dir
                } else {
                    cli.config_dir.as_deref()
                };
                attach_marker_recovery_context(
                    openprx::config::Config::load_or_init_with_config_dir(load_dir).await,
                    marker_redirect.as_ref(),
                )?
            };
            let config = if let Some(secret) = provider_secret {
                crate::runtime::host_bootstrap::store_provider_key(config, &secret)
                    .await
                    .with_context(|| {
                        let dir_text = target.display().to_string();
                        openprx::i18n::tr_args("init.error.provider_key_not_stored", &[("dir", &dir_text)])
                    })?
            } else {
                config
            };
            if let Some(decision) = &decision {
                let text = match decision_secret {
                    Some(secret) => decision
                        .apply_hosted(config, secret)
                        .await
                        .with_context(|| openprx::i18n::tr("init.error.decision_setup_failed"))?,
                    None => decision
                        .apply(config)
                        .await
                        .with_context(|| openprx::i18n::tr("init.error.decision_setup_failed"))?,
                };
                print!("{text}");
                println!(
                    "{}",
                    openprx::i18n::tr_args("init.status.decision_configured", &[("kind", decision.kind.as_str())])
                );
            }
            if should_persist_active_marker {
                initialization::select_workspace(&target)
                    .await
                    .with_context(|| openprx::i18n::tr("init.error.workspace_selection_failed"))?;
            }
            None
        };
        if let Some(config) = autostart_config {
            // Non-dispatch direct call (init autostart): no dispatch-level
            // signal task is wired here, so use the explicitly-named
            // never-cancelled token. Termination is via the process default.
            channels::start_channels(config, crate::runtime::shutdown::never_cancelled_shutdown()).await?;
        }
        return Ok(());
    }

    anyhow::bail!("{}", openprx::i18n::tr("init.error.unexpected_command"))
}
