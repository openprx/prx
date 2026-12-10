//! `/project` slash-command parsing and read-only status/list formatters.

use std::path::{Path, PathBuf};

use crate::chat::commands::CommandArgCandidate;
use crate::config::Config;
use crate::config::project_identity::{
    EffectiveProjectTrust, ProjectRegistryEntry, ProjectSessionAccess, evaluate_stored_entry_trust,
    list_registered_projects,
};
use crate::i18n::{LocaleId, catalog};

/// Second-level slash-menu subcommand candidates for `/project`.
pub const PROJECT_CANDIDATES: &[CommandArgCandidate] = &[
    CommandArgCandidate {
        value: "status",
        description: "Show active project path and trust status",
    },
    CommandArgCandidate {
        value: "list",
        description: "List personal workspace and registered projects",
    },
    CommandArgCandidate {
        value: "switch",
        description: "Switch active session between personal workspace and a trusted project",
    },
    CommandArgCandidate {
        value: "trust",
        description: "Confirm trust for the current or specified project path",
    },
    CommandArgCandidate {
        value: "revoke",
        description: "Revoke trust for the current or specified project",
    },
];

/// Parsed `/project` slash command intent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectSlashCommand {
    Status,
    List,
    Switch { target: String },
    Trust { target: Option<String> },
    Revoke { target: Option<String> },
    InvalidUsage,
}

/// Whether `input` is a `/project` command.
#[must_use]
pub fn is_project_command(input: &str) -> bool {
    let trimmed = input.trim();
    trimmed == "/project" || trimmed.starts_with("/project ")
}

/// Whether `input` is a read-only `/project` inspection command safe to answer
/// locally during an active provider turn (`/project`, `/project status`, `/project list`).
#[must_use]
pub fn is_read_only_project_command(input: &str) -> bool {
    matches!(
        parse_project_slash_command(input),
        Some(ProjectSlashCommand::Status | ProjectSlashCommand::List)
    )
}

/// Parse `/project ...` into a [`ProjectSlashCommand`], returning `None` if `input`
/// does not address `/project`.
#[must_use]
pub fn parse_project_slash_command(input: &str) -> Option<ProjectSlashCommand> {
    let trimmed = input.trim();
    if trimmed == "/project" {
        return Some(ProjectSlashCommand::Status);
    }
    let rest = trimmed.strip_prefix("/project ")?.trim();
    if rest.is_empty() || rest.eq_ignore_ascii_case("status") {
        return Some(ProjectSlashCommand::Status);
    }
    if rest.eq_ignore_ascii_case("list") || rest.eq_ignore_ascii_case("ls") {
        return Some(ProjectSlashCommand::List);
    }
    if rest.eq_ignore_ascii_case("switch") {
        return Some(ProjectSlashCommand::InvalidUsage);
    }
    if let Some(arg) = rest.strip_prefix("switch ") {
        let target = arg.trim();
        if target.is_empty() {
            return Some(ProjectSlashCommand::InvalidUsage);
        }
        return Some(ProjectSlashCommand::Switch {
            target: target.to_string(),
        });
    }
    if rest.eq_ignore_ascii_case("trust") {
        return Some(ProjectSlashCommand::Trust { target: None });
    }
    if let Some(arg) = rest.strip_prefix("trust ") {
        let target = arg.trim();
        return Some(ProjectSlashCommand::Trust {
            target: (!target.is_empty()).then(|| target.to_string()),
        });
    }
    if rest.eq_ignore_ascii_case("revoke") || rest.eq_ignore_ascii_case("untrust") {
        return Some(ProjectSlashCommand::Revoke { target: None });
    }
    if let Some(arg) = rest.strip_prefix("revoke ").or_else(|| rest.strip_prefix("untrust ")) {
        let target = arg.trim();
        return Some(ProjectSlashCommand::Revoke {
            target: (!target.is_empty()).then(|| target.to_string()),
        });
    }
    Some(ProjectSlashCommand::InvalidUsage)
}

/// Localized label for a [`ProjectSessionAccess`] mode.
#[must_use]
pub fn localized_session_access_in(access: ProjectSessionAccess, locale: LocaleId) -> String {
    match access {
        ProjectSessionAccess::PersonalWorkspace => catalog::lookup(locale, "chat.project.badge.personal"),
        ProjectSessionAccess::Trusted => catalog::lookup(locale, "chat.project.badge.trusted"),
        ProjectSessionAccess::ReadOnly => catalog::lookup(locale, "chat.project.badge.read_only"),
    }
}

/// Localized label for an [`EffectiveProjectTrust`] posture.
#[must_use]
pub fn localized_effective_trust_in(trust: &EffectiveProjectTrust, locale: LocaleId) -> String {
    match trust {
        EffectiveProjectTrust::Trusted => catalog::lookup(locale, "chat.project.status.trusted"),
        EffectiveProjectTrust::UntrustedNew => catalog::lookup(locale, "chat.project.status.untrusted"),
        EffectiveProjectTrust::LegacyUnconfirmed => catalog::lookup(locale, "chat.project.status.unconfirmed"),
        EffectiveProjectTrust::Revoked => catalog::lookup(locale, "chat.project.status.revoked"),
        EffectiveProjectTrust::PathChanged { previous_trusted_root } => catalog::lookup_args(
            locale,
            "chat.project.status.path_changed",
            &[("previous_root", &previous_trusted_root.display().to_string())],
        ),
    }
}

/// Short localized badge slug for project switcher rows.
#[must_use]
pub fn localized_trust_badge_in(trust: &EffectiveProjectTrust, locale: LocaleId) -> String {
    match trust {
        EffectiveProjectTrust::Trusted => catalog::lookup(locale, "chat.project.badge.trusted"),
        EffectiveProjectTrust::UntrustedNew => catalog::lookup(locale, "chat.project.badge.untrusted"),
        EffectiveProjectTrust::LegacyUnconfirmed => catalog::lookup(locale, "chat.project.badge.unconfirmed"),
        EffectiveProjectTrust::Revoked => catalog::lookup(locale, "chat.project.badge.revoked"),
        EffectiveProjectTrust::PathChanged { .. } => catalog::lookup(locale, "chat.project.badge.path_changed"),
    }
}

fn canonical_display_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Format `/project status` output for the active `config`.
#[must_use]
pub fn format_project_status_for_config(config: &Config) -> String {
    format_project_status_for_config_in(config, crate::i18n::active_locale())
}

#[must_use]
pub fn format_project_status_for_config_in(config: &Config, locale: LocaleId) -> String {
    let personal_path = canonical_display_path(&config.workspace_dir);
    match config.runtime_project_context.as_ref() {
        None => catalog::lookup_args(
            locale,
            "chat.project.current_personal",
            &[
                ("name", &catalog::lookup(locale, "chat.project.personal_name")),
                ("path", &personal_path.display().to_string()),
                (
                    "status",
                    &localized_session_access_in(ProjectSessionAccess::PersonalWorkspace, locale),
                ),
            ],
        ),
        Some(ctx) if ctx.access == ProjectSessionAccess::PersonalWorkspace => catalog::lookup_args(
            locale,
            "chat.project.current_personal",
            &[
                ("name", &catalog::lookup(locale, "chat.project.personal_name")),
                ("path", &personal_path.display().to_string()),
                (
                    "status",
                    &localized_session_access_in(ProjectSessionAccess::PersonalWorkspace, locale),
                ),
            ],
        ),
        Some(ctx) => {
            let pid = ctx.project_id.as_deref().unwrap_or("-");
            let live_badge = match ctx.access {
                ProjectSessionAccess::ReadOnly => localized_session_access_in(ProjectSessionAccess::ReadOnly, locale),
                ProjectSessionAccess::Trusted => {
                    // Reflect live revocation if the operator ran `/project revoke` in this session.
                    let stored = list_registered_projects(&config.workspace_dir)
                        .ok()
                        .and_then(|entries| {
                            entries.into_iter().find(|entry| {
                                ctx.project_id.as_deref() == Some(entry.project_id.as_str())
                                    || entry.project_root == ctx.project_root
                            })
                        });
                    stored.map_or_else(
                        || localized_session_access_in(ProjectSessionAccess::Trusted, locale),
                        |entry| localized_trust_badge_in(&evaluate_stored_entry_trust(&entry), locale),
                    )
                }
                ProjectSessionAccess::PersonalWorkspace => {
                    localized_session_access_in(ProjectSessionAccess::PersonalWorkspace, locale)
                }
            };
            catalog::lookup_args(
                locale,
                "chat.project.current_external",
                &[
                    ("name", &ctx.project_name),
                    ("path", &ctx.project_root.display().to_string()),
                    ("project_id", pid),
                    ("status", &live_badge),
                ],
            )
        }
    }
}

/// Format a single-line active project summary for `/status`.
#[must_use]
pub fn format_project_inline_summary_in(config: &Config, locale: LocaleId) -> String {
    let personal_path = canonical_display_path(&config.workspace_dir);
    match config.runtime_project_context.as_ref() {
        None => format!(
            "{} ({}) [{}]",
            catalog::lookup(locale, "chat.project.personal_name"),
            personal_path.display(),
            localized_session_access_in(ProjectSessionAccess::PersonalWorkspace, locale)
        ),
        Some(ctx) if ctx.access == ProjectSessionAccess::PersonalWorkspace => format!(
            "{} ({}) [{}]",
            catalog::lookup(locale, "chat.project.personal_name"),
            personal_path.display(),
            localized_session_access_in(ProjectSessionAccess::PersonalWorkspace, locale)
        ),
        Some(ctx) => {
            let pid = ctx.project_id.as_deref().unwrap_or("-");
            let badge = match ctx.access {
                ProjectSessionAccess::ReadOnly => localized_session_access_in(ProjectSessionAccess::ReadOnly, locale),
                ProjectSessionAccess::Trusted => list_registered_projects(&config.workspace_dir)
                    .ok()
                    .and_then(|entries| {
                        entries.into_iter().find(|entry| {
                            ctx.project_id.as_deref() == Some(entry.project_id.as_str())
                                || entry.project_root == ctx.project_root
                        })
                    })
                    .map_or_else(
                        || localized_session_access_in(ProjectSessionAccess::Trusted, locale),
                        |entry| localized_trust_badge_in(&evaluate_stored_entry_trust(&entry), locale),
                    ),
                ProjectSessionAccess::PersonalWorkspace => {
                    localized_session_access_in(ProjectSessionAccess::PersonalWorkspace, locale)
                }
            };
            format!(
                "{} ({}, id={pid}) [{badge}]",
                ctx.project_name,
                ctx.project_root.display()
            )
        }
    }
}

/// Format `/project list` project switcher view showing Personal Workspace and
/// every entry in `<workspace_dir>/state/projects.json` with name, path, ID, and trust status.
#[must_use]
pub fn format_project_list_for_config(config: &Config) -> String {
    format_project_list_for_config_in(config, crate::i18n::active_locale())
}

#[must_use]
pub fn format_project_list_for_config_in(config: &Config, locale: LocaleId) -> String {
    let mut lines = Vec::new();
    lines.push(catalog::lookup(locale, "chat.project.list_header"));

    let personal_path = canonical_display_path(&config.workspace_dir);
    let active_ctx = config.runtime_project_context.as_ref();
    let is_personal_active = active_ctx.is_none_or(|ctx| ctx.access == ProjectSessionAccess::PersonalWorkspace);
    let personal_marker = if is_personal_active { "*" } else { " " };
    let personal_name = catalog::lookup(locale, "chat.project.personal_name");
    let personal_badge = localized_session_access_in(ProjectSessionAccess::PersonalWorkspace, locale);
    lines.push(format!(
        "  {personal_marker} {personal_name} [{personal_badge}] \u{2014} {}",
        personal_path.display()
    ));

    let entries: Vec<ProjectRegistryEntry> = list_registered_projects(&config.workspace_dir).unwrap_or_default();
    let mut active_read_only_listed = false;

    for entry in &entries {
        let name = entry
            .display_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                entry
                    .project_root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("project")
                    .to_string()
            });
        let is_active = active_ctx.is_some_and(|ctx| {
            ctx.access != ProjectSessionAccess::PersonalWorkspace
                && (ctx.project_id.as_deref() == Some(entry.project_id.as_str())
                    || ctx.project_root == entry.project_root)
        });
        if is_active {
            active_read_only_listed = true;
        }
        let marker = if is_active { "*" } else { " " };
        let trust = evaluate_stored_entry_trust(entry);
        let badge = if is_active && active_ctx.is_some_and(|ctx| ctx.access == ProjectSessionAccess::ReadOnly) {
            format!(
                "{}, {}",
                localized_session_access_in(ProjectSessionAccess::ReadOnly, locale),
                localized_trust_badge_in(&trust, locale)
            )
        } else {
            localized_trust_badge_in(&trust, locale)
        };
        lines.push(format!(
            "  {marker} {name} ({}) [{badge}] \u{2014} {}",
            entry.project_id,
            entry.project_root.display()
        ));
    }

    if let Some(ctx) = active_ctx
        && ctx.access == ProjectSessionAccess::ReadOnly
        && !active_read_only_listed
    {
        let ro_badge = localized_session_access_in(ProjectSessionAccess::ReadOnly, locale);
        lines.push(format!(
            "  * {} [{ro_badge}] \u{2014} {}",
            ctx.project_name,
            ctx.project_root.display()
        ));
    }

    if entries.is_empty() && !active_ctx.is_some_and(|ctx| ctx.access == ProjectSessionAccess::ReadOnly) {
        lines.push(format!("  {}", catalog::lookup(locale, "chat.project.list_empty")));
    }

    lines.push(catalog::lookup(locale, "chat.project.list_footer"));
    lines.join("\n")
}
