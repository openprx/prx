//! CLI command handlers for `prx integrations list` and `prx integrations info`.

use super::registry;
use super::types::{IntegrationCategory, IntegrationEntry, IntegrationStatus, availability_badge};
use crate::capability::CapabilityAvailabilityLevel;
use crate::config::Config;

/// Dispatch `prx integrations` subcommands against the loaded configuration.
pub fn handle_command(subcommand: crate::IntegrationCommands, cfg: &Config) -> anyhow::Result<()> {
    match subcommand {
        crate::IntegrationCommands::List => {
            render_catalog_overview(cfg);
            Ok(())
        }
        crate::IntegrationCommands::Info { name } => render_entry_detail(cfg, &name),
    }
}

fn render_catalog_overview(cfg: &Config) {
    let catalog = registry::all_integrations();
    let mut declared_total = 0_usize;
    let mut configured_total = 0_usize;
    let mut ready_total = 0_usize;
    let mut healthy_total = 0_usize;

    for item in &catalog {
        match item.availability(cfg).level {
            CapabilityAvailabilityLevel::Declared => declared_total += 1,
            CapabilityAvailabilityLevel::Configured => configured_total += 1,
            CapabilityAvailabilityLevel::Ready => ready_total += 1,
            CapabilityAvailabilityLevel::Healthy => healthy_total += 1,
        }
    }

    println!("Integrations ({} total):", catalog.len());
    println!(
        "  Declared: {declared_total}  Configured: {configured_total}  Ready: {ready_total}  Healthy: {healthy_total}"
    );
    println!();

    for group in IntegrationCategory::all() {
        let mut printed_header = false;
        for item in catalog.iter().filter(|candidate| candidate.category == *group) {
            if !printed_header {
                println!("{}:", group.label());
                printed_header = true;
            }
            let avail = item.availability(cfg);
            let tier = avail.level.label().to_ascii_lowercase();
            println!(
                "  {:<18} {:<12} {} — {}",
                item.name, tier, item.description, avail.reason
            );
        }
        if printed_header {
            println!();
        }
    }
}

fn render_entry_detail(cfg: &Config, requested_name: &str) -> anyhow::Result<()> {
    let catalog = registry::all_integrations();
    let Some(item) = find_by_name(&catalog, requested_name) else {
        anyhow::bail!(
            "Unknown integration: {requested_name}. Check README for supported integrations or run `prx init --interactive` to configure channels/providers."
        );
    };

    let raw_status = (item.status_fn)(cfg);
    let avail = item.availability(cfg);
    let (badge, tier_title) = availability_badge(avail.level);

    println!();
    println!(
        "  {badge} {} — {}",
        console::style(item.name).white().bold(),
        item.description
    );
    println!("  Category: {}", item.category.label());
    println!("  Status:   {tier_title}");
    println!("  Reason:   {}", avail.reason);
    println!();

    if let Some((heading, lines)) = quickstart_notes(item.name) {
        println!("  {heading}:");
        for step in lines {
            println!("    {step}");
        }
    } else if raw_status == IntegrationStatus::Planned {
        println!("  This integration is planned.");
        println!("  Track progress: https://github.com/openprx/prx");
    }

    println!();
    Ok(())
}

fn find_by_name<'a>(catalog: &'a [IntegrationEntry], query: &str) -> Option<&'a IntegrationEntry> {
    catalog.iter().find(|candidate| {
        candidate.name.eq_ignore_ascii_case(query) || candidate.name.to_lowercase() == query.to_lowercase()
    })
}

fn quickstart_notes(entry_name: &str) -> Option<(&'static str, &'static [&'static str])> {
    match entry_name {
        "Telegram" => Some((
            "Setup",
            &[
                "1. Contact @BotFather in Telegram to register a bot token",
                "2. Run `prx init` to store the bot configuration",
                "3. Launch listeners via `prx channel start`",
            ],
        )),
        "Discord" => Some((
            "Setup",
            &[
                "1. Open https://discord.com/developers/applications and create a bot",
                "2. Enable the MESSAGE CONTENT privileged gateway intent",
                "3. Run `prx init` with the generated bot token",
            ],
        )),
        "Slack" => Some((
            "Setup",
            &[
                "1. Create a workspace app at https://api.slack.com/apps",
                "2. Grant bot token scopes and install the app to your workspace",
                "3. Configure credentials via `prx init`",
            ],
        )),
        "OpenRouter" => Some((
            "Setup",
            &[
                "1. Issue an API key from https://openrouter.ai/keys",
                "2. Configure provider credentials with `prx init`",
            ],
        )),
        "Ollama" => Some((
            "Setup",
            &[
                "1. Install Ollama locally and pull a model (for example `ollama pull llama3`)",
                "2. Set `default_provider = \"ollama\"` in config.toml",
            ],
        )),
        "iMessage" => Some((
            "Setup (macOS only)",
            &[
                "Bridges incoming and outgoing messages through macOS AppleScript.",
                "Grant Full Disk Access in System Settings -> Privacy & Security.",
            ],
        )),
        "GitHub" => Some((
            "Setup",
            &[
                "1. Generate a personal access token at https://github.com/settings/tokens",
                "2. Configure `[integrations.github]` in integrations.toml",
            ],
        )),
        "Browser" => Some((
            "Built-in",
            &["Drives local Chrome/Chromium instances for automated web workflows."],
        )),
        "Cron" => Some((
            "Built-in",
            &["Manages recurring workspace schedules; inspect jobs with `prx cron list`."],
        )),
        "Webhooks" => Some((
            "Built-in",
            &["Exposes HTTP webhook receivers when running `prx gateway`."],
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_list_covers_all_nine_groups() {
        let groups = IntegrationCategory::all();
        assert_eq!(groups.len(), 9, "catalog must expose all nine integration groups");

        let headings: Vec<&str> = groups.iter().map(|group| group.label()).collect();
        for expected in [
            "Chat Providers",
            "AI Models",
            "Productivity",
            "Music & Audio",
            "Smart Home",
            "Tools & Automation",
            "Media & Creative",
            "Social",
            "Platforms",
        ] {
            assert!(headings.contains(&expected), "missing category heading {expected}");
        }
    }

    #[test]
    fn info_lookup_matches_case_insensitively() {
        let default_cfg = Config::default();
        let sample = registry::all_integrations()
            .first()
            .expect("test: catalog is non-empty")
            .name
            .to_ascii_lowercase();

        handle_command(crate::IntegrationCommands::Info { name: sample }, &default_cfg)
            .expect("test: lowercase integration lookup succeeds");
    }

    #[test]
    fn info_lookup_rejects_unregistered_name() {
        let default_cfg = Config::default();
        let outcome = handle_command(
            crate::IntegrationCommands::Info {
                name: "nonexistent-prx-adapter".to_owned(),
            },
            &default_cfg,
        );
        let err_msg = outcome.expect_err("test: unknown integration must fail").to_string();
        assert!(
            err_msg.contains("Unknown integration"),
            "error should identify unknown integration, got: {err_msg}"
        );
    }

    #[test]
    fn list_command_renders_without_error() {
        let default_cfg = Config::default();
        handle_command(crate::IntegrationCommands::List, &default_cfg)
            .expect("test: listing integrations succeeds on default config");
    }
}
