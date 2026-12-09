//! Pre-context external project trust gate, CLI `prx project` subcommands, and
//! live `prx chat` `/project` session switching.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::io::{self, BufRead, IsTerminal as _, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use serde::Serialize;

use super::binding;
use super::commands::project::{
    ProjectSlashCommand, format_project_list_for_config, format_project_status_for_config,
    localized_effective_trust_in, localized_session_access_in, localized_trust_badge_in, parse_project_slash_command,
};
use super::session_store::{
    bind_session_project_attribution, load_latest_session_reconciled_for_config, saved_chat_sessions_for_config,
};
use super::session_switch::{
    ChatSwitchCtx, apply_chat_session_switch, fresh_chat_session, record_child_summaries_awaited,
};
use crate::ProjectCommands;
use crate::config::project_identity::{
    ChatProjectResolution, DiscoveredExternalProject, EffectiveProjectTrust, ProjectSessionAccess,
    RuntimeProjectContext, confirm_project_trust, discover_chat_project_candidate, discover_external_project_at,
    evaluate_stored_entry_trust, find_registered_project, list_registered_projects, revoke_project_trust,
};
use crate::config::{Config, ConfigGeneration, RuntimeConfig};
use crate::i18n::{LocaleId, catalog};
use crate::memory::Memory;
use crate::providers::Provider;
use crate::runtime::bootstrap::AppContext;
use crate::runtime::turn_publication::TurnRuntimeService;
use crate::security::AutonomyLevel;
use crate::tools::Tool;

const MAX_PROMPT_ATTEMPTS: usize = 3;

/// Operator choice at the pre-context external project startup prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectStartupChoice {
    Trust,
    ReadOnly,
    Reject,
}

/// Outcome of the pre-context startup gate before `RuntimeBootstrap::build`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectStartupOutcome {
    /// Proceed with `prx chat` startup using the updated `Config`.
    Proceed,
    /// Operator selected Reject & exit; return cleanly (`Ok(())`) without bootstrap.
    ExitCleanly,
}

/// Parse one trimmed choice line from the interactive trust prompt.
#[must_use]
pub fn parse_startup_choice(raw: &str) -> Option<ProjectStartupChoice> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "1" | "t" | "trust" | "y" | "yes" => Some(ProjectStartupChoice::Trust),
        "2" | "r" | "ro" | "readonly" | "read-only" => Some(ProjectStartupChoice::ReadOnly),
        "3" | "n" | "no" | "q" | "quit" | "exit" | "reject" => Some(ProjectStartupChoice::Reject),
        _ => None,
    }
}

fn current_home_dir() -> Option<PathBuf> {
    crate::config::user_home_dir()
}

/// Clamp `config` in-memory for a `ReadOnly` external project inspection session.
///
/// Enforces read-only tool autonomy, disables session/event/autosave writes, and
/// leaves `active_project_id` unset so nothing writes `state/projects.json`,
/// `.prx-project-id`, or `projects/<id>/`.
pub fn apply_read_only_external_project_clamp(config: &mut Config, project: &DiscoveredExternalProject) {
    config.runtime.workdir = Some(project.project_root.clone());
    config.active_project_id = None;
    config.runtime_project_context = Some(RuntimeProjectContext {
        project_id: None,
        project_name: project.project_name.clone(),
        project_root: project.project_root.clone(),
        access: ProjectSessionAccess::ReadOnly,
        is_existing: project.is_existing_project,
    });
    config.autonomy.level = AutonomyLevel::ReadOnly;
    config.memory.auto_save = false;
    config.memory.events.record_user_messages = false;
    config.memory.events.record_assistant_messages = false;
    config.memory.events.record_tool_events = false;
}

/// Bind `config` in-memory to a confirmed `Trusted` external project without
/// altering `[autonomy]` or any `SecurityPolicy` tool capability.
pub fn apply_trusted_external_project_context(
    config: &mut Config,
    project_id: String,
    project_name: String,
    project_root: PathBuf,
    is_existing: bool,
) {
    config.runtime.workdir = Some(project_root.clone());
    config.active_project_id = Some(project_id.clone());
    config.runtime_project_context = Some(RuntimeProjectContext {
        project_id: Some(project_id),
        project_name,
        project_root,
        access: ProjectSessionAccess::Trusted,
        is_existing,
    });
}

fn format_registration_label_in(project: &DiscoveredExternalProject, locale: LocaleId) -> String {
    if project.is_existing_project {
        catalog::lookup_args(
            locale,
            "chat.project.registration.existing",
            &[("project_id", &project.project_id)],
        )
    } else {
        catalog::lookup(locale, "chat.project.registration.new")
    }
}

/// Format the non-interactive safety error when an untrusted external project is
/// opened with `--message` or non-TTY standard input/output.
#[must_use]
pub fn format_noninteractive_trust_error_in(project: &DiscoveredExternalProject, locale: LocaleId) -> String {
    let registration = format_registration_label_in(project, locale);
    let trust_state = localized_effective_trust_in(&project.effective_trust, locale);
    let root_str = project.project_root.display().to_string();
    catalog::lookup_args(
        locale,
        "chat.project.noninteractive_refused",
        &[
            ("name", &project.project_name),
            ("path", &root_str),
            ("registration", &registration),
            ("trust_status", &trust_state),
        ],
    )
}

fn render_startup_prompt_in(project: &DiscoveredExternalProject, locale: LocaleId) -> String {
    let mut lines = Vec::new();
    lines.push(String::new());
    lines.push(catalog::lookup(locale, "chat.project.prompt.header"));
    lines.push(format!(
        "  {}",
        catalog::lookup_args(locale, "chat.project.prompt.name", &[("name", &project.project_name)])
    ));
    lines.push(format!(
        "  {}",
        catalog::lookup_args(
            locale,
            "chat.project.prompt.root",
            &[("path", &project.project_root.display().to_string())],
        )
    ));
    if project.launched_from != project.project_root {
        lines.push(format!(
            "  {}",
            catalog::lookup_args(
                locale,
                "chat.project.prompt.detected_from",
                &[("path", &project.launched_from.display().to_string())],
            )
        ));
    }
    lines.push(format!(
        "  {}",
        catalog::lookup_args(
            locale,
            "chat.project.prompt.registration",
            &[("registration", &format_registration_label_in(project, locale))],
        )
    ));
    lines.push(format!(
        "  {}",
        catalog::lookup_args(
            locale,
            "chat.project.prompt.trust_state",
            &[(
                "trust_status",
                &localized_effective_trust_in(&project.effective_trust, locale)
            )],
        )
    ));
    lines.push(String::new());
    lines.push(format!(
        "  {}",
        catalog::lookup(locale, "chat.project.prompt.permission_note")
    ));
    lines.push(String::new());
    lines.push(format!(
        "  {}",
        catalog::lookup(locale, "chat.project.prompt.choice_trust")
    ));
    lines.push(format!(
        "  {}",
        catalog::lookup(locale, "chat.project.prompt.choice_readonly")
    ));
    lines.push(format!(
        "  {}",
        catalog::lookup(locale, "chat.project.prompt.choice_reject")
    ));
    lines.push(String::new());
    lines.join("\n")
}

/// Run the pre-context external project gate using the live process environment
/// and terminal streams (`stdin` + `stderr`).
pub fn gate_chat_project_startup(
    config: &mut Config,
    explicit_workdir: Option<&Path>,
    has_one_shot_message: bool,
    list_sessions: bool,
    has_transcript: bool,
) -> Result<ProjectStartupOutcome> {
    if (list_sessions || has_transcript) && explicit_workdir.is_none() && config.runtime.workdir.is_none() {
        return Ok(ProjectStartupOutcome::Proceed);
    }
    if let Some(state_dir) = config.config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        crate::i18n::init_for_state_dir(state_dir);
    }
    let cwd = std::env::current_dir().ok();
    let home = current_home_dir();
    let stdin_is_tty = io::stdin().is_terminal();
    let out_is_tty = io::stderr().is_terminal() || io::stdout().is_terminal();
    let interactive_tty = !has_one_shot_message && !list_sessions && !has_transcript && stdin_is_tty && out_is_tty;

    let stdin = io::stdin();
    let stderr = io::stderr();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut writer = stderr.lock();
    gate_chat_project_startup_with_io(
        config,
        explicit_workdir,
        cwd.as_deref(),
        home.as_deref(),
        interactive_tty,
        &mut reader,
        &mut writer,
    )
}

/// Deterministic, I/O-injectable pre-context external project gate.
///
/// Runs before `RuntimeBootstrap::build`, provider construction, skill loading,
/// system prompt assembly, or session resume.
pub fn gate_chat_project_startup_with_io<R, W>(
    config: &mut Config,
    explicit_workdir: Option<&Path>,
    current_dir: Option<&Path>,
    home_dir: Option<&Path>,
    interactive_tty: bool,
    reader: &mut R,
    writer: &mut W,
) -> Result<ProjectStartupOutcome>
where
    R: BufRead,
    W: Write,
{
    gate_chat_project_startup_with_io_in(
        config,
        explicit_workdir,
        current_dir,
        home_dir,
        interactive_tty,
        reader,
        writer,
        crate::i18n::active_locale(),
    )
}

/// Locale-explicit variant of [`gate_chat_project_startup_with_io`].
pub fn gate_chat_project_startup_with_io_in<R, W>(
    config: &mut Config,
    explicit_workdir: Option<&Path>,
    current_dir: Option<&Path>,
    home_dir: Option<&Path>,
    interactive_tty: bool,
    reader: &mut R,
    writer: &mut W,
    locale: LocaleId,
) -> Result<ProjectStartupOutcome>
where
    R: BufRead,
    W: Write,
{
    if let Some(root) = explicit_workdir {
        RuntimeConfig::validate_workdir(root)?;
    }

    let resolution = discover_chat_project_candidate(config, explicit_workdir, current_dir, home_dir)
        .context("Failed to inspect active project directory")?;

    match resolution {
        ChatProjectResolution::PersonalWorkspace => {
            config.runtime.workdir = None;
            config.active_project_id = None;
            config.runtime_project_context = None;
            Ok(ProjectStartupOutcome::Proceed)
        }
        ChatProjectResolution::External(project) => {
            if project.effective_trust.is_trusted() {
                apply_trusted_external_project_context(
                    config,
                    project.project_id,
                    project.project_name,
                    project.project_root,
                    true,
                );
                config.validate()?;
                return Ok(ProjectStartupOutcome::Proceed);
            }

            if !interactive_tty {
                bail!("{}", format_noninteractive_trust_error_in(&project, locale));
            }

            writeln!(writer, "{}", render_startup_prompt_in(&project, locale))?;
            let prompt_line = catalog::lookup(locale, "chat.project.prompt.select");

            for attempt in 0..MAX_PROMPT_ATTEMPTS {
                write!(writer, "{prompt_line}")?;
                writer.flush()?;

                let mut line = String::new();
                let bytes = reader.read_line(&mut line)?;
                if bytes == 0 {
                    writeln!(writer)?;
                    writeln!(writer, "{}", catalog::lookup(locale, "chat.project.prompt.rejected"))?;
                    writer.flush()?;
                    return Ok(ProjectStartupOutcome::ExitCleanly);
                }

                match parse_startup_choice(&line) {
                    Some(ProjectStartupChoice::Trust) => {
                        let entry = confirm_project_trust(&config.workspace_dir, &project)
                            .context("Failed to persist project trust decision")?;
                        apply_trusted_external_project_context(
                            config,
                            entry.project_id,
                            project.project_name,
                            project.project_root,
                            true,
                        );
                        config.validate()?;
                        return Ok(ProjectStartupOutcome::Proceed);
                    }
                    Some(ProjectStartupChoice::ReadOnly) => {
                        apply_read_only_external_project_clamp(config, &project);
                        config.validate()?;
                        return Ok(ProjectStartupOutcome::Proceed);
                    }
                    Some(ProjectStartupChoice::Reject) => {
                        writeln!(writer, "{}", catalog::lookup(locale, "chat.project.prompt.rejected"))?;
                        writer.flush()?;
                        return Ok(ProjectStartupOutcome::ExitCleanly);
                    }
                    None => {
                        if attempt + 1 < MAX_PROMPT_ATTEMPTS {
                            writeln!(writer, "{}", catalog::lookup(locale, "chat.project.prompt.invalid"))?;
                        }
                    }
                }
            }

            writeln!(writer, "{}", catalog::lookup(locale, "chat.project.prompt.rejected"))?;
            writer.flush()?;
            Ok(ProjectStartupOutcome::ExitCleanly)
        }
    }
}

// ── CLI `prx project` subcommands ────────────────────────────────────────────

#[derive(Debug, Serialize)]
struct ProjectStatusJson {
    scope: &'static str,
    project_name: String,
    project_root: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    launched_from: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    is_existing_project: bool,
    trust_status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_trusted_root: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct ProjectListItemJson {
    scope: &'static str,
    project_name: String,
    project_root: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    trust_status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    trusted_root: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trust_updated_at: Option<String>,
}

/// Execute `prx project status|list|trust|revoke`.
pub fn handle_project_cli_command(command: ProjectCommands, config: &Config) -> Result<()> {
    if let Some(state_dir) = config.config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        crate::i18n::init_for_state_dir(state_dir);
    }
    let locale = crate::i18n::active_locale();
    let cwd = std::env::current_dir().ok();
    let home = current_home_dir();

    match command {
        ProjectCommands::Status { workdir, json } => {
            if let Some(ref dir) = workdir {
                RuntimeConfig::validate_workdir(dir)?;
            }
            let resolution =
                discover_chat_project_candidate(config, workdir.as_deref(), cwd.as_deref(), home.as_deref())?;
            match resolution {
                ChatProjectResolution::PersonalWorkspace => {
                    let ws_path =
                        std::fs::canonicalize(&config.workspace_dir).unwrap_or_else(|_| config.workspace_dir.clone());
                    if json {
                        let report = ProjectStatusJson {
                            scope: "personal",
                            project_name: catalog::lookup(locale, "chat.project.personal_name"),
                            project_root: ws_path,
                            launched_from: cwd,
                            project_id: None,
                            is_existing_project: true,
                            trust_status: "personal",
                            previous_trusted_root: None,
                        };
                        println!("{}", serde_json::to_string_pretty(&report)?);
                    } else {
                        println!(
                            "{}",
                            catalog::lookup_args(
                                locale,
                                "chat.project.current_personal",
                                &[
                                    ("name", &catalog::lookup(locale, "chat.project.personal_name")),
                                    ("path", &ws_path.display().to_string()),
                                    (
                                        "status",
                                        &localized_session_access_in(ProjectSessionAccess::PersonalWorkspace, locale)
                                    ),
                                ],
                            )
                        );
                    }
                }
                ChatProjectResolution::External(project) => {
                    let prev_root = match &project.effective_trust {
                        EffectiveProjectTrust::PathChanged { previous_trusted_root } => {
                            Some(previous_trusted_root.clone())
                        }
                        _ => None,
                    };
                    if json {
                        let report = ProjectStatusJson {
                            scope: "external",
                            project_name: project.project_name,
                            project_root: project.project_root,
                            launched_from: Some(project.launched_from),
                            project_id: Some(project.project_id),
                            is_existing_project: project.is_existing_project,
                            trust_status: project.effective_trust.status_slug(),
                            previous_trusted_root: prev_root,
                        };
                        println!("{}", serde_json::to_string_pretty(&report)?);
                    } else {
                        println!(
                            "{}",
                            catalog::lookup_args(
                                locale,
                                "chat.project.current_external",
                                &[
                                    ("name", &project.project_name),
                                    ("path", &project.project_root.display().to_string()),
                                    ("project_id", &project.project_id),
                                    (
                                        "status",
                                        &localized_effective_trust_in(&project.effective_trust, locale)
                                    ),
                                ],
                            )
                        );
                    }
                }
            }
        }
        ProjectCommands::List { json } => {
            if json {
                let ws_path =
                    std::fs::canonicalize(&config.workspace_dir).unwrap_or_else(|_| config.workspace_dir.clone());
                let mut rows = vec![ProjectListItemJson {
                    scope: "personal",
                    project_name: catalog::lookup(locale, "chat.project.personal_name"),
                    project_root: ws_path,
                    project_id: None,
                    trust_status: "personal",
                    trusted_root: None,
                    trust_updated_at: None,
                }];
                for entry in list_registered_projects(&config.workspace_dir)? {
                    let eff = evaluate_stored_entry_trust(&entry);
                    let name = entry
                        .display_name
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| {
                            entry
                                .project_root
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("project")
                                .to_string()
                        });
                    rows.push(ProjectListItemJson {
                        scope: "external",
                        project_name: name,
                        project_root: entry.project_root,
                        project_id: Some(entry.project_id),
                        trust_status: eff.status_slug(),
                        trusted_root: entry.trusted_root,
                        trust_updated_at: entry.trust_updated_at,
                    });
                }
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else {
                println!("{}", format_project_list_for_config(config));
            }
        }
        ProjectCommands::Trust { path } => {
            let raw_dir = match path {
                Some(p) => p,
                None => cwd.context("Failed to resolve current working directory")?,
            };
            let validated = RuntimeConfig::validate_workdir(&raw_dir)?;
            let canon_workspace =
                std::fs::canonicalize(&config.workspace_dir).unwrap_or_else(|_| config.workspace_dir.clone());
            if validated == canon_workspace {
                println!(
                    "{}",
                    catalog::lookup_args(
                        locale,
                        "chat.project.personal_already_active",
                        &[("path", &canon_workspace.display().to_string())],
                    )
                );
                return Ok(());
            }
            let discovered = discover_external_project_at(&config.workspace_dir, &validated, home.as_deref())?;
            let entry = confirm_project_trust(&config.workspace_dir, &discovered)?;
            println!(
                "{}",
                catalog::lookup_args(
                    locale,
                    "chat.project.trust_confirmed",
                    &[
                        ("name", &discovered.project_name),
                        ("project_id", &entry.project_id),
                        ("path", &entry.project_root.display().to_string()),
                    ],
                )
            );
        }
        ProjectCommands::Revoke { target } => {
            let Some(entry) = revoke_project_trust(&config.workspace_dir, &target, cwd.as_deref())? else {
                bail!(
                    "{}",
                    catalog::lookup_args(locale, "chat.project.not_found", &[("target", target.trim())])
                );
            };
            let name = entry
                .display_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("project");
            println!(
                "{}",
                catalog::lookup_args(
                    locale,
                    "chat.project.trust_revoked",
                    &[
                        ("name", name),
                        ("project_id", &entry.project_id),
                        ("path", &entry.project_root.display().to_string()),
                    ],
                )
            );
        }
    }
    Ok(())
}

// ── Live `prx chat` `/project` execution ─────────────────────────────────────

pub(super) struct LiveChatProjectSwitchEnv<'a> {
    pub(super) ctx: &'a Arc<AppContext>,
    pub(super) config: &'a mut Arc<Config>,
    pub(super) current_generation: &'a mut Arc<ConfigGeneration>,
    pub(super) turn_service: &'a mut Arc<TurnRuntimeService>,
    pub(super) provider_binding: &'a mut Option<binding::ChatProviderBinding>,
    pub(super) provider: &'a Arc<dyn Provider>,
    pub(super) provider_name: &'a str,
    pub(super) model_name: &'a str,
    pub(super) mem: &'a Arc<dyn Memory>,
    pub(super) workspace_id: &'a str,
    pub(super) tools_registry: &'a Arc<Vec<Box<dyn Tool>>>,
}

async fn apply_live_project_scope_transition(
    env: LiveChatProjectSwitchEnv<'_>,
    mut switch_ctx: ChatSwitchCtx<'_>,
    next_workdir: Option<PathBuf>,
    next_project_id: Option<String>,
    next_runtime_context: Option<RuntimeProjectContext>,
) -> Result<()> {
    record_child_summaries_awaited(switch_ctx.chat_sessions, switch_ctx.chat_dispatcher, switch_ctx.commits)
        .await
        .map_err(|e| anyhow::anyhow!("Project switch aborted: failed to save current session: {e}"))?;

    let next_generation =
        env.ctx
            .config_manager
            .publish_chat_project_context(next_workdir, next_project_id, next_runtime_context)?;
    let next_config = Arc::clone(&next_generation.effective);
    let next_binding =
        binding::ChatProviderBinding::capture(&next_generation, env.provider, env.provider_name, env.model_name)?;
    let next_service = crate::runtime::turn_publication::TurnPublication {
        generation: Arc::clone(&next_generation),
        registry: Arc::clone(env.tools_registry),
        mcp_tool: env.ctx.mcp_tool.clone(),
        security: Arc::clone(&env.ctx.security),
        observer: Arc::clone(&env.ctx.observer),
        hooks: Arc::clone(&env.ctx.hooks),
        memory: Arc::clone(env.mem),
        plugin_generation: {
            #[cfg(feature = "wasm-plugins")]
            {
                env.ctx
                    .plugin_runtime
                    .as_ref()
                    .map_or(0, |runtime| runtime.generation_id())
            }
            #[cfg(not(feature = "wasm-plugins"))]
            {
                0
            }
        },
    }
    .publish_scoped(
        crate::tools::capability::turn_state::TurnSurfaceKind::Interactive,
        None,
        None,
    )
    .await?;

    if let Some(tracker) = crate::runtime::turn_cleanup::current_tracker() {
        tracker.retain_service(Arc::clone(&next_service));
    }

    *env.current_generation = next_generation;
    *env.config = Arc::clone(&next_config);
    *env.provider_binding = next_binding;
    *env.turn_service = next_service;
    switch_ctx.config = env.config;

    let current_mode = switch_ctx.chat_session.session().mode;
    let (target_session, persist_new) =
        match load_latest_session_reconciled_for_config(env.mem.as_ref(), env.workspace_id, env.config).await? {
            Some((loaded, _)) => (loaded, false),
            None => {
                let mut created = fresh_chat_session(env.provider_name, env.model_name, current_mode);
                bind_session_project_attribution(&mut created, env.config);
                (created, true)
            }
        };

    let active_session_id = target_session.id.clone();
    #[cfg(feature = "terminal-tui")]
    let chat_mirror_ref = Arc::clone(switch_ctx.chat_mirror);
    let chat_dispatcher_ref = switch_ctx.chat_dispatcher.clone();

    apply_chat_session_switch(switch_ctx, target_session, persist_new).await?;

    #[cfg(feature = "terminal-tui")]
    if let Ok(scoped_sessions) = saved_chat_sessions_for_config(env.mem.as_ref(), env.config).await {
        let entries = scoped_sessions
            .iter()
            .map(|s| crate::chat::session::SavedSessionPickerEntry::from_session(s, &active_session_id))
            .collect::<Vec<_>>();
        let sources = {
            let mut mirror = chat_mirror_ref.lock();
            mirror.saved_sessions_cache = entries;
            mirror.provider_model_catalog = crate::chat::tui::slash_provider_model_catalog_from_config(env.config);
            mirror.model_routes = Arc::from(env.config.model_routes.as_slice());
            crate::chat::action::Action::SlashMenuSourcesUpdated {
                saved_sessions: mirror.saved_sessions_cache.clone(),
                provider_model_catalog: mirror.provider_model_catalog.clone(),
            }
        };
        let _ = chat_dispatcher_ref.dispatch_or_log(sources, "chat.slash_menu_sources_project_switch");
    }
    #[cfg(not(feature = "terminal-tui"))]
    let _ = (&active_session_id, &chat_dispatcher_ref);

    Ok(())
}

/// Execute `/project ...` inside the interactive `prx chat` command loop.
pub(super) async fn handle_live_chat_project_command(
    input: &str,
    env: LiveChatProjectSwitchEnv<'_>,
    switch_ctx: ChatSwitchCtx<'_>,
) -> String {
    let locale = crate::i18n::active_locale();
    let Some(parsed) = parse_project_slash_command(input) else {
        return catalog::lookup(locale, "chat.project.usage");
    };

    match parsed {
        ProjectSlashCommand::Status => format_project_status_for_config(env.config),
        ProjectSlashCommand::List => format_project_list_for_config(env.config),
        ProjectSlashCommand::InvalidUsage => catalog::lookup(locale, "chat.project.usage"),
        ProjectSlashCommand::Trust { target } => {
            let home = current_home_dir();
            let candidate_path = match target.as_deref() {
                Some(raw) => PathBuf::from(raw),
                None => match env.config.runtime_project_context.as_ref() {
                    Some(ctx) if ctx.access != ProjectSessionAccess::PersonalWorkspace => ctx.project_root.clone(),
                    _ => return catalog::lookup(locale, "chat.project.trust_requires_path"),
                },
            };
            let validated = match RuntimeConfig::validate_workdir(&candidate_path) {
                Ok(dir) => dir,
                Err(err) => return format!("{err}"),
            };
            let canon_workspace =
                std::fs::canonicalize(&env.config.workspace_dir).unwrap_or_else(|_| env.config.workspace_dir.clone());
            if validated == canon_workspace {
                return catalog::lookup_args(
                    locale,
                    "chat.project.personal_already_active",
                    &[("path", &canon_workspace.display().to_string())],
                );
            }
            let discovered = match discover_external_project_at(&env.config.workspace_dir, &validated, home.as_deref())
            {
                Ok(d) => d,
                Err(err) => return format!("{err}"),
            };
            let entry = match confirm_project_trust(&env.config.workspace_dir, &discovered) {
                Ok(e) => e,
                Err(err) => return format!("{err}"),
            };

            if env.config.is_read_only_external_project() {
                return catalog::lookup_args(
                    locale,
                    "chat.project.trust_confirmed_restart_readonly",
                    &[
                        ("name", &discovered.project_name),
                        ("project_id", &entry.project_id),
                        ("path", &entry.project_root.display().to_string()),
                    ],
                );
            }

            let is_current_external = env
                .config
                .runtime_project_context
                .as_ref()
                .is_some_and(|ctx| ctx.project_root == entry.project_root);
            if target.is_none() || is_current_external {
                let next_ctx = RuntimeProjectContext {
                    project_id: Some(entry.project_id.clone()),
                    project_name: discovered.project_name.clone(),
                    project_root: entry.project_root.clone(),
                    access: ProjectSessionAccess::Trusted,
                    is_existing: true,
                };
                if let Err(err) = apply_live_project_scope_transition(
                    env,
                    switch_ctx,
                    Some(entry.project_root.clone()),
                    Some(entry.project_id.clone()),
                    Some(next_ctx),
                )
                .await
                {
                    return format!("{err}");
                }
            }

            catalog::lookup_args(
                locale,
                "chat.project.trust_confirmed",
                &[
                    ("name", &discovered.project_name),
                    ("project_id", &entry.project_id),
                    ("path", &entry.project_root.display().to_string()),
                ],
            )
        }
        ProjectSlashCommand::Revoke { target } => {
            let selector = match target {
                Some(raw) => raw,
                None => match env.config.runtime_project_context.as_ref() {
                    Some(ctx) if ctx.access != ProjectSessionAccess::PersonalWorkspace => ctx
                        .project_id
                        .clone()
                        .unwrap_or_else(|| ctx.project_root.to_string_lossy().into_owned()),
                    _ => return catalog::lookup(locale, "chat.project.revoke_requires_target"),
                },
            };
            let cwd = std::env::current_dir().ok();
            let revoked = match revoke_project_trust(&env.config.workspace_dir, &selector, cwd.as_deref()) {
                Ok(Some(entry)) => entry,
                Ok(None) => {
                    return catalog::lookup_args(locale, "chat.project.not_found", &[("target", selector.trim())]);
                }
                Err(err) => return format!("{err}"),
            };
            let name = revoked
                .display_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "project".to_string());

            let active_matches = env.config.runtime_project_context.as_ref().is_some_and(|ctx| {
                ctx.access == ProjectSessionAccess::Trusted
                    && (ctx.project_id.as_deref() == Some(revoked.project_id.as_str())
                        || ctx.project_root == revoked.project_root)
            });

            if active_matches {
                let personal_path = std::fs::canonicalize(&env.config.workspace_dir)
                    .unwrap_or_else(|_| env.config.workspace_dir.clone());
                if let Err(err) = apply_live_project_scope_transition(env, switch_ctx, None, None, None).await {
                    return format!("{err}");
                }
                return catalog::lookup_args(
                    locale,
                    "chat.project.trust_revoked_switched_personal",
                    &[
                        ("name", &name),
                        ("project_id", &revoked.project_id),
                        ("path", &revoked.project_root.display().to_string()),
                        ("personal_path", &personal_path.display().to_string()),
                    ],
                );
            }

            catalog::lookup_args(
                locale,
                "chat.project.trust_revoked",
                &[
                    ("name", &name),
                    ("project_id", &revoked.project_id),
                    ("path", &revoked.project_root.display().to_string()),
                ],
            )
        }
        ProjectSlashCommand::Switch { target } => {
            if env.config.is_read_only_external_project() {
                return catalog::lookup(locale, "chat.project.switch_blocked_in_readonly");
            }
            let trimmed = target.trim();
            let canon_workspace =
                std::fs::canonicalize(&env.config.workspace_dir).unwrap_or_else(|_| env.config.workspace_dir.clone());

            let switch_to_personal = trimmed.eq_ignore_ascii_case("personal")
                || trimmed.eq_ignore_ascii_case("workspace")
                || std::fs::canonicalize(Path::new(trimmed)).is_ok_and(|p| p == canon_workspace);

            if switch_to_personal {
                if env
                    .config
                    .runtime_project_context
                    .as_ref()
                    .is_none_or(|ctx| ctx.access == ProjectSessionAccess::PersonalWorkspace)
                {
                    return catalog::lookup_args(
                        locale,
                        "chat.project.personal_already_active",
                        &[("path", &canon_workspace.display().to_string())],
                    );
                }
                if let Err(err) = apply_live_project_scope_transition(env, switch_ctx, None, None, None).await {
                    return format!("{err}");
                }
                return catalog::lookup_args(
                    locale,
                    "chat.project.switched_personal",
                    &[
                        ("name", &catalog::lookup(locale, "chat.project.personal_name")),
                        ("path", &canon_workspace.display().to_string()),
                        (
                            "status",
                            &localized_session_access_in(ProjectSessionAccess::PersonalWorkspace, locale),
                        ),
                    ],
                );
            }

            let cwd = std::env::current_dir().ok();
            let home = current_home_dir();
            let registered = match find_registered_project(&env.config.workspace_dir, trimmed, cwd.as_deref()) {
                Ok(entry) => entry,
                Err(err) => return format!("{err}"),
            };

            let target_dir = if let Some(ref entry) = registered {
                if !entry.project_root.is_dir() {
                    let eff = evaluate_stored_entry_trust(entry);
                    let name = entry.display_name.as_deref().unwrap_or("project");
                    return catalog::lookup_args(
                        locale,
                        "chat.project.switch_refused_untrusted",
                        &[
                            ("name", name),
                            ("path", &entry.project_root.display().to_string()),
                            ("status", &localized_trust_badge_in(&eff, locale)),
                        ],
                    );
                }
                entry.project_root.clone()
            } else {
                match RuntimeConfig::validate_workdir(Path::new(trimmed)) {
                    Ok(dir) => dir,
                    Err(_) => {
                        return catalog::lookup_args(locale, "chat.project.not_found", &[("target", trimmed)]);
                    }
                }
            };

            let discovered = match discover_external_project_at(&env.config.workspace_dir, &target_dir, home.as_deref())
            {
                Ok(d) => d,
                Err(err) => return format!("{err}"),
            };

            if !discovered.effective_trust.is_trusted() {
                return catalog::lookup_args(
                    locale,
                    "chat.project.switch_refused_untrusted",
                    &[
                        ("name", &discovered.project_name),
                        ("path", &discovered.project_root.display().to_string()),
                        ("status", &localized_trust_badge_in(&discovered.effective_trust, locale)),
                    ],
                );
            }

            let next_ctx = RuntimeProjectContext {
                project_id: Some(discovered.project_id.clone()),
                project_name: discovered.project_name.clone(),
                project_root: discovered.project_root.clone(),
                access: ProjectSessionAccess::Trusted,
                is_existing: true,
            };
            if let Err(err) = apply_live_project_scope_transition(
                env,
                switch_ctx,
                Some(discovered.project_root.clone()),
                Some(discovered.project_id.clone()),
                Some(next_ctx),
            )
            .await
            {
                return format!("{err}");
            }

            catalog::lookup_args(
                locale,
                "chat.project.switched_external",
                &[
                    ("name", &discovered.project_name),
                    ("project_id", &discovered.project_id),
                    ("path", &discovered.project_root.display().to_string()),
                    (
                        "status",
                        &localized_session_access_in(ProjectSessionAccess::Trusted, locale),
                    ),
                ],
            )
        }
    }
}

#[cfg(test)]
mod tests;
