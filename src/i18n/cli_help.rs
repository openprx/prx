//! Runtime localization of `clap::Command` help text for non-English locales.
//!
//! Keeps `#[derive(Parser)]` clean and preserves exact English CLI flags,
//! subcommand names, and `--json` output contracts.

use super::locale::LocaleId;
use super::{active_locale, tr};

const SUBCOMMAND_HELP_KEYS: &[(&str, &str)] = &[
    ("init", "cli.subcommand.init"),
    ("chat", "cli.subcommand.chat"),
    ("agent", "cli.subcommand.agent"),
    ("daemon", "cli.subcommand.daemon"),
    ("gateway", "cli.subcommand.gateway"),
    ("status", "cli.subcommand.status"),
    ("doctor", "cli.subcommand.doctor"),
    ("config", "cli.subcommand.config"),
    ("auth", "cli.subcommand.auth"),
    ("models", "cli.subcommand.models"),
    ("providers", "cli.subcommand.providers"),
    ("channel", "cli.subcommand.channel"),
    ("skills", "cli.subcommand.skills"),
    ("mcp", "cli.subcommand.mcp"),
    ("cron", "cli.subcommand.cron"),
    ("xin", "cli.subcommand.xin"),
    ("memory", "cli.subcommand.memory"),
    ("sessions", "cli.subcommand.sessions"),
    ("service", "cli.subcommand.service"),
    ("approval", "cli.subcommand.approval"),
    ("token", "cli.subcommand.token"),
    ("decision-engine", "cli.subcommand.decision_engine"),
];

/// Localize top-level and subcommand `about` strings and global flags when
/// the active locale is not English.
#[must_use]
pub fn localize_clap_command(mut cmd: clap::Command) -> clap::Command {
    if active_locale() == LocaleId::En {
        return cmd;
    }

    cmd = cmd.about(tr("cli.about"));
    cmd = cmd.mut_arg("config_dir", |arg| arg.help(tr("cli.arg.config_dir")));
    cmd = cmd.mut_arg("lang", |arg| arg.help(tr("cli.arg.lang")));

    for (name, key) in SUBCOMMAND_HELP_KEYS {
        if cmd.find_subcommand(name).is_some() {
            let desc = tr(key);
            cmd = cmd.mut_subcommand(name, |sub| sub.about(desc));
        }
    }

    cmd
}
