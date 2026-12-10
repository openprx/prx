use super::{Confirm, Input, Result, Select, print_bullet, style};

// ── Step 4: Tunnel ──────────────────────────────────────────────

#[allow(clippy::too_many_lines)]
pub(super) fn setup_tunnel() -> Result<crate::config::TunnelConfig> {
    use crate::config::schema::{
        CloudflareTunnelConfig, CustomTunnelConfig, NgrokTunnelConfig, TailscaleTunnelConfig, TunnelConfig,
    };

    print_bullet(&crate::i18n::tr("init.tunnel.intro_expose"));
    print_bullet(&crate::i18n::tr("init.tunnel.intro_skip"));
    println!();

    let option_keys = [
        "init.tunnel.opt.skip",
        "init.tunnel.opt.cloudflare",
        "init.tunnel.opt.tailscale",
        "init.tunnel.opt.ngrok",
        "init.tunnel.opt.custom",
    ];

    let choice = Select::new()
        .with_prompt_key("init.tunnel.select_prompt")
        .item_keys(&option_keys)
        .default(0)
        .interact()?;

    let config = match choice {
        1 => {
            println!();
            print_bullet(&crate::i18n::tr("init.tunnel.cloudflare.hint"));
            let tunnel_value: String = Input::new()
                .with_prompt_key("init.tunnel.cloudflare.token_prompt")
                .interact_text()?;
            if tunnel_value.trim().is_empty() {
                println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                TunnelConfig::default()
            } else {
                let provider_label = style("Cloudflare").green().to_string();
                println!(
                    "  {} {}",
                    style("✓").green().bold(),
                    crate::i18n::tr_args("init.tunnel.configured", &[("value", &provider_label)])
                );
                TunnelConfig {
                    provider: "cloudflare".into(),
                    cloudflare: Some(CloudflareTunnelConfig { token: tunnel_value }),
                    ..TunnelConfig::default()
                }
            }
        }
        2 => {
            println!();
            print_bullet(&crate::i18n::tr("init.tunnel.tailscale.hint"));
            let funnel = Confirm::new()
                .with_prompt_key("init.tunnel.tailscale.funnel_prompt")
                .default(false)
                .interact()?;
            let mode = if funnel {
                crate::i18n::tr("init.tunnel.tailscale.mode_funnel")
            } else {
                crate::i18n::tr("init.tunnel.tailscale.mode_serve")
            };
            let value = format!("{} ({mode})", style("Tailscale").green());
            println!(
                "  {} {}",
                style("✓").green().bold(),
                crate::i18n::tr_args("init.tunnel.configured", &[("value", &value)])
            );
            TunnelConfig {
                provider: "tailscale".into(),
                tailscale: Some(TailscaleTunnelConfig { funnel, hostname: None }),
                ..TunnelConfig::default()
            }
        }
        3 => {
            println!();
            print_bullet(&crate::i18n::tr("init.tunnel.ngrok.hint"));
            let auth_token: String = Input::new()
                .with_prompt_key("init.tunnel.ngrok.token_prompt")
                .interact_text()?;
            if auth_token.trim().is_empty() {
                println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                TunnelConfig::default()
            } else {
                let domain: String = Input::new()
                    .with_prompt_key("init.tunnel.ngrok.domain_prompt")
                    .allow_empty(true)
                    .interact_text()?;
                let provider_label = style("ngrok").green().to_string();
                println!(
                    "  {} {}",
                    style("✓").green().bold(),
                    crate::i18n::tr_args("init.tunnel.configured", &[("value", &provider_label)])
                );
                TunnelConfig {
                    provider: "ngrok".into(),
                    ngrok: Some(NgrokTunnelConfig {
                        auth_token,
                        domain: if domain.is_empty() { None } else { Some(domain) },
                    }),
                    ..TunnelConfig::default()
                }
            }
        }
        4 => {
            println!();
            print_bullet(&crate::i18n::tr("init.tunnel.custom.hint_enter"));
            print_bullet(&crate::i18n::tr("init.tunnel.custom.hint_placeholders"));
            print_bullet(&crate::i18n::tr("init.tunnel.custom.hint_example"));
            let cmd: String = Input::new()
                .with_prompt_key("init.tunnel.custom.cmd_prompt")
                .interact_text()?;
            if cmd.trim().is_empty() {
                println!("  {} {}", style("→").dim(), crate::i18n::tr("init.common.skipped"));
                TunnelConfig::default()
            } else {
                let value = format!(
                    "{} ({})",
                    style(crate::i18n::tr("init.tunnel.custom.label")).green(),
                    style(&cmd).dim()
                );
                println!(
                    "  {} {}",
                    style("✓").green().bold(),
                    crate::i18n::tr_args("init.tunnel.configured", &[("value", &value)])
                );
                TunnelConfig {
                    provider: "custom".into(),
                    custom: Some(CustomTunnelConfig {
                        start_command: cmd,
                        health_url: None,
                        url_pattern: None,
                    }),
                    ..TunnelConfig::default()
                }
            }
        }
        _ => {
            let value = style(crate::i18n::tr("init.tunnel.none_local")).dim().to_string();
            println!(
                "  {} {}",
                style("✓").green().bold(),
                crate::i18n::tr_args("init.tunnel.configured", &[("value", &value)])
            );
            TunnelConfig::default()
        }
    };

    Ok(config)
}
