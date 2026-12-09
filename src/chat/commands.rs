//! Slash command handling for `prx chat`.
//!
//! Each command is a pure function that **returns** its output (instead of
//! `println!`-ing) so the caller can route it into the ratatui mirror via
//! [`super::tui::TuiState::push_system_message`]. Raw mode + alternate screen
//! mean a bare `\n` does not auto-carriage-return; printing directly to
//! stdout from inside the TUI produces ladder-shaped garbled output (the
//! historic `/help` bug). The mirror sink takes care of `\r\n` handling and
//! line-wrapping inside its own widget layer.
//!
//! Tests below still use the legacy `classify_mode_command` helper because
//! exercising `dispatch` requires a memory backend and tool registry.
#![allow(clippy::print_stdout)]

pub mod aware;
pub mod mcp;
pub mod msg;
pub mod project;
pub mod status;

use super::session;
use crate::memory::Memory;
use crate::tools::Tool;
use anyhow::Result;
use serde::Serialize;

// Re-export `ChatMode` from the lib crate so the chat slash-command parser
// and the tool-execution loop share the same type without crossing the
// lib/bin module boundary.
pub use crate::agent::turn_contracts::ChatMode;

/// Outcome of a slash-command dispatch.
pub enum CommandResult {
    /// Command was handled with no user-visible output (or output was
    /// already routed elsewhere). Caller should `continue` (skip LLM turn).
    Handled,
    /// Command was handled and produced text the caller MUST display to the
    /// user (typically via `TuiState::push_system_message`). Caller should
    /// then `continue` the loop.
    HandledWithOutput(String),
    /// Input was not a command — proceed with normal LLM turn.
    NotACommand,
    /// /quit or /exit — break the loop.
    Quit,
    /// /plan, /edit, /auto — caller should update session mode + display the
    /// confirmation message via `push_system_message`, then `continue` (skip
    /// LLM turn). The mode change is returned to the caller so [`ChatMode`]
    /// stays out of this module's `CommandContext` (which only carries
    /// immutable borrows).
    SetMode(ChatMode),
    /// /bg, /sessions, /kill (and later session commands) — `dispatch` only
    /// parses these; the chat main loop executes them because it owns the
    /// mutable session runtime state (registry handle + provider/model strings),
    /// which the immutable [`CommandContext`] cannot touch.
    SessionAction(super::sessions::SessionCommand),
    /// /resume — saved chat-session history command. The chat main loop owns
    /// the mutable session identity, provider history, reducer, and child-session
    /// registry, so this module only parses the intent.
    ResumeAction(ResumeCommand),
    /// /branch and /rewind — saved chat-session history mutation commands. The
    /// chat main loop owns persistence, approval, and holder realignment, so this
    /// module only parses the intent.
    HistoryAction(HistoryCommand),
    /// /apply — apply the latest fenced unified diff block from the conversation.
    /// The chat main loop owns the TUI-only approval gate and workspace writes.
    ApplyAction(ApplyCommand),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeCommand {
    List,
    Last,
    Id(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryCommand {
    BranchList,
    Branch(String),
    Rewind(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyCommand {
    Latest,
    Index(usize),
}

/// Context passed to command handlers (borrows from the main loop).
pub struct CommandContext<'a> {
    pub model_name: &'a str,
    pub provider_name: &'a str,
    pub chat_session: &'a session::ChatSession,
    pub tools_registry: &'a [Box<dyn Tool>],
    pub mem: &'a dyn Memory,
}

/// One authoritative slash-command metadata row used by `/help` and the TUI
/// slash menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSpec {
    /// Canonical command inserted by the slash menu, including the leading `/`.
    pub name: &'static str,
    /// Alternate command spellings accepted by the parser.
    pub aliases: &'static [&'static str],
    /// Argument hint displayed after the command name.
    pub args_hint: &'static str,
    /// Operator-facing description.
    pub description: &'static str,
    /// Machine-readable first argument metadata for slash-menu drill-down.
    pub arg: CommandArgSpec,
}

/// Static argument candidate row used by second-level slash-menu drill-down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandArgCandidate {
    pub value: &'static str,
    pub description: &'static str,
}

/// Candidate source for a slash command's first/next argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandArgSource {
    /// No argument candidates; do not open a second-level menu.
    None,
    /// Argument is free text and intentionally has no candidates.
    FreeText,
    /// Fixed candidates defined directly in the command registry.
    Static(&'static [CommandArgCandidate]),
    /// Theme names accepted by the chat renderer.
    Themes,
    /// Locale tags accepted by `/lang`.
    Locales,
    /// Current live child sessions from the session switcher cache.
    LiveSessions,
    /// Persisted chat sessions plus the static `last` selector.
    SavedSessions,
    /// Known provider names from the provider registry.
    Providers,
    /// Models for the current provider, if enumerable.
    CurrentProviderModels,
    /// Second provider argument: models for the provider typed as arg 1.
    ProviderModels,
}

/// Machine-readable first argument metadata for slash-menu drill-down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandArgSpec {
    pub source: CommandArgSource,
    /// Fixed argument options merged alongside dynamic candidates at arg index 0.
    pub static_options: &'static [CommandArgCandidate],
}

impl CommandArgSpec {
    #[must_use]
    pub const fn new(source: CommandArgSource) -> Self {
        Self {
            source,
            static_options: &[],
        }
    }

    #[must_use]
    pub const fn with_static_options(source: CommandArgSource, static_options: &'static [CommandArgCandidate]) -> Self {
        Self { source, static_options }
    }
}

impl CommandSpec {
    #[must_use]
    pub fn display_name(self) -> String {
        if self.aliases.is_empty() {
            self.name.to_string()
        } else {
            format!("{} {}", self.name, self.aliases.join(" "))
        }
    }

    #[must_use]
    pub fn usage(self) -> String {
        if self.args_hint.is_empty() {
            self.display_name()
        } else {
            format!("{} {}", self.display_name(), self.args_hint)
        }
    }

    #[must_use]
    pub fn description_key(self) -> Option<&'static str> {
        match self.name {
            "/msg" => Some("chat.cmd.desc.msg"),
            "/help" => Some("chat.cmd.desc.help"),
            "/clear" => Some("chat.cmd.desc.clear"),
            "/new" => Some("chat.cmd.desc.new"),
            "/model" => Some("chat.cmd.desc.model"),
            "/level" => Some("chat.cmd.desc.level"),
            "/provider" => Some("chat.cmd.desc.provider"),
            "/tools" => Some("chat.cmd.desc.tools"),
            "/mcp" => Some("chat.cmd.desc.mcp"),
            "/project" => Some("chat.cmd.desc.project"),
            "/aware" => Some("chat.cmd.desc.aware"),
            "/memory" => Some("chat.cmd.desc.memory"),
            "/resume" => Some("chat.cmd.desc.resume"),
            "/branch" => Some("chat.cmd.desc.branch"),
            "/rewind" => Some("chat.cmd.desc.rewind"),
            "/apply" => Some("chat.cmd.desc.apply"),
            "/status" => Some("chat.cmd.desc.status"),
            "/cost" => Some("chat.cmd.desc.cost"),
            "/workers" => Some("chat.cmd.desc.workers"),
            "/queue" => Some("chat.cmd.desc.queue"),
            "/compact" => Some("chat.cmd.desc.compact"),
            "/export" => Some("chat.cmd.desc.export"),
            "/copy" => Some("chat.cmd.desc.copy"),
            "/mouse" => Some("chat.cmd.desc.mouse"),
            "/theme" => Some("chat.theme.description"),
            "/lang" => Some("chat.lang.description"),
            "/plan" => Some("chat.cmd.desc.plan"),
            "/edit" => Some("chat.cmd.desc.edit"),
            "/auto" => Some("chat.cmd.desc.auto"),
            "/bg" => Some("chat.cmd.desc.bg"),
            "/sessions" => Some("chat.cmd.desc.sessions"),
            "/shell" => Some("chat.cmd.desc.shell"),
            "/pty" => Some("chat.cmd.desc.pty"),
            "/transcript" => Some("chat.cmd.desc.transcript"),
            "/diff" => Some("chat.cmd.desc.diff"),
            "/attach" => Some("chat.cmd.desc.attach"),
            "/logs" => Some("chat.cmd.desc.logs"),
            "/steer" => Some("chat.cmd.desc.steer"),
            "/kill" => Some("chat.cmd.desc.kill"),
            "/detach" => Some("chat.cmd.desc.detach"),
            "/approve" => Some("chat.cmd.desc.approve"),
            "/deny" => Some("chat.cmd.desc.deny"),
            "/quit" => Some("chat.cmd.desc.quit"),
            _ => None,
        }
    }

    #[must_use]
    pub fn localized_description(self) -> String {
        self.localized_description_in(crate::i18n::active_locale())
    }

    #[must_use]
    pub fn localized_description_in(self, locale: crate::i18n::LocaleId) -> String {
        let Some(key) = self.description_key() else {
            return self.description.to_string();
        };
        crate::i18n::catalog::lookup(locale, key)
    }
}

impl CommandArgCandidate {
    #[must_use]
    pub fn localized_description(self) -> String {
        self.localized_description_in(crate::i18n::active_locale())
    }

    #[must_use]
    pub fn localized_description_in(self, locale: crate::i18n::LocaleId) -> String {
        let key = match self.value {
            "md" => "chat.cmd.arg.export_md",
            "json" => "chat.cmd.arg.export_json",
            "--cached" => "chat.cmd.arg.diff_cached",
            "--daemon" => "chat.cmd.arg.daemon_scope",
            "low" => "chat.cmd.arg.level_low",
            "medium" => "chat.cmd.arg.level_medium",
            "high" => "chat.cmd.arg.level_high",
            "save-default" => "chat.cmd.arg.model_save_default",
            "status" => "chat.cmd.arg.status",
            "cancel" => "chat.cmd.arg.workers_cancel",
            "native" => "chat.cmd.arg.mouse_native",
            "app" => "chat.cmd.arg.mouse_app",
            "list" => "chat.cmd.arg.project_list",
            "switch" => "chat.cmd.arg.project_switch",
            "trust" => "chat.cmd.arg.project_trust",
            "revoke" => "chat.cmd.arg.project_revoke",
            "on" => "chat.cmd.arg.aware_on",
            "off" => "chat.cmd.arg.aware_off",
            _ => return self.description.to_string(),
        };
        crate::i18n::catalog::lookup(locale, key)
    }
}

const NO_ARG: CommandArgSpec = CommandArgSpec::new(CommandArgSource::None);

const FREE_TEXT_ARG: CommandArgSpec = CommandArgSpec::new(CommandArgSource::FreeText);

const MODEL_STATIC_CANDIDATES: &[CommandArgCandidate] = &[CommandArgCandidate {
    value: "save-default",
    description: "Save the current model and level as default",
}];

const QUEUE_CANDIDATES: &[CommandArgCandidate] = &[CommandArgCandidate {
    value: "status",
    description: "Show current status",
}];

const WORKERS_CANDIDATES: &[CommandArgCandidate] = &[
    CommandArgCandidate {
        value: "status",
        description: "Show current status",
    },
    CommandArgCandidate {
        value: "cancel",
        description: "Cancel a running provider worker (w#N)",
    },
];

const MOUSE_CANDIDATES: &[CommandArgCandidate] = &[
    CommandArgCandidate {
        value: "native",
        description: "Use native terminal mouse selection",
    },
    CommandArgCandidate {
        value: "app",
        description: "Use in-app mouse scrolling and drag selection",
    },
];

const EXPORT_CANDIDATES: &[CommandArgCandidate] = &[
    CommandArgCandidate {
        value: "md",
        description: "Markdown transcript",
    },
    CommandArgCandidate {
        value: "json",
        description: "JSON transcript",
    },
];

const DIFF_CANDIDATES: &[CommandArgCandidate] = &[CommandArgCandidate {
    value: "--cached",
    description: "Show staged changes",
}];

/// The `--daemon` scope flag: the same command, pointed at the work a daemon
/// process holds instead of this chat's own child sessions.
const DAEMON_SCOPE_CANDIDATES: &[CommandArgCandidate] = &[CommandArgCandidate {
    value: "--daemon",
    description: "Address the daemon's tasks instead of this chat's sessions",
}];

/// Priority input prefixes accepted before message text by `input_queue`.
/// These are message prefixes (requiring trailing content), not standalone slash commands.
pub const INPUT_PREFIX_SPECS: &[&str] = &["/now", "/priority", "!!"];

/// Single source of truth for user-visible chat slash commands.
pub const COMMAND_SPECS: &[CommandSpec] = &[
    CommandSpec {
        name: "/msg",
        aliases: &[],
        args_hint: "<target> <text>",
        description: "Message a session; /msg uses the same durable mailbox as sessions_send. Remote copies cannot be erased here.",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/help",
        aliases: &[],
        args_hint: "",
        description: "Show this help message",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/clear",
        aliases: &[],
        args_hint: "",
        description: "Start a new session; preserve stored memories",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/new",
        aliases: &[],
        args_hint: "",
        description: "Save this session and start a new one",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/model",
        aliases: &[],
        args_hint: "[name [level]] | save-default",
        description: "Show or switch model",
        arg: CommandArgSpec::with_static_options(CommandArgSource::CurrentProviderModels, MODEL_STATIC_CANDIDATES),
    },
    CommandSpec {
        name: "/level",
        aliases: &[],
        args_hint: "<low|medium|high|xhigh|default>",
        description: "Choose a model level for this session",
        arg: CommandArgSpec::new(CommandArgSource::Static(super::model_commands::EFFORT_CANDIDATES)),
    },
    CommandSpec {
        name: "/provider",
        aliases: &[],
        args_hint: "[name [model]]",
        description: "Show or hot-switch provider",
        arg: CommandArgSpec::new(CommandArgSource::Providers),
    },
    CommandSpec {
        name: "/tools",
        aliases: &[],
        args_hint: "[name]",
        description: "List tools, or show a tool's description and availability",
        arg: FREE_TEXT_ARG,
    },
    CommandSpec {
        name: "/mcp",
        aliases: &[],
        args_hint: "",
        description: "Show configured MCP servers and status",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/project",
        aliases: &[],
        args_hint: "[status|list|switch <target>|trust [path]|revoke [target]]",
        description: "Inspect, switch, trust, or revoke external project context",
        arg: CommandArgSpec::new(CommandArgSource::Static(project::PROJECT_CANDIDATES)),
    },
    CommandSpec {
        name: "/aware",
        aliases: &[],
        args_hint: "[status|on|off]",
        description: "Open read-only instance overview drawer or toggle operational awareness",
        arg: CommandArgSpec::new(CommandArgSource::Static(aware::AWARE_CANDIDATES)),
    },
    CommandSpec {
        name: "/memory",
        aliases: &[],
        args_hint: "<query>",
        description: "Search memory",
        arg: FREE_TEXT_ARG,
    },
    CommandSpec {
        name: "/resume",
        aliases: &[],
        args_hint: "[last|id]",
        description: "List or switch saved chat sessions",
        arg: CommandArgSpec::new(CommandArgSource::SavedSessions),
    },
    CommandSpec {
        name: "/branch",
        aliases: &[],
        args_hint: "[N]",
        description: "List turn boundaries or fork the first N messages",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/rewind",
        aliases: &[],
        args_hint: "<N>",
        description: "Trim this session to the first N messages with approval",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/apply",
        aliases: &[],
        args_hint: "[N]",
        description: "Apply a fenced diff block with approval",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/status",
        aliases: &[],
        args_hint: "",
        description: "Show session, model, token/cost, instance, task, queue, and MCP status",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/cost",
        aliases: &[],
        args_hint: "",
        description: "Show token usage estimate",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/workers",
        aliases: &[],
        args_hint: "[status | cancel w#N]",
        description: "Show main provider worker status",
        arg: CommandArgSpec::new(CommandArgSource::Static(WORKERS_CANDIDATES)),
    },
    CommandSpec {
        name: "/queue",
        aliases: &[],
        args_hint: "[status]",
        description: "Show queued input backlog status",
        arg: CommandArgSpec::new(CommandArgSource::Static(QUEUE_CANDIDATES)),
    },
    CommandSpec {
        name: "/compact",
        aliases: &[],
        args_hint: "[focus]",
        description: "Compact conversation context",
        arg: FREE_TEXT_ARG,
    },
    CommandSpec {
        name: "/export",
        aliases: &[],
        args_hint: "[md|json]",
        description: "Export conversation transcript",
        arg: CommandArgSpec::new(CommandArgSource::Static(EXPORT_CANDIDATES)),
    },
    CommandSpec {
        name: "/copy",
        aliases: &[],
        args_hint: "[latest|N]",
        description: "Copy latest or Nth previous assistant reply",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/mouse",
        aliases: &[],
        args_hint: "[native|app]",
        description: "Toggle native terminal mouse selection (Alt+M)",
        arg: CommandArgSpec::new(CommandArgSource::Static(MOUSE_CANDIDATES)),
    },
    CommandSpec {
        name: "/theme",
        aliases: &[],
        args_hint: "[jade|cyber|amber|crimson|mono]",
        description: "Show or switch terminal color theme live",
        arg: CommandArgSpec::new(CommandArgSource::Themes),
    },
    CommandSpec {
        name: "/lang",
        aliases: &["/language"],
        args_hint: "[auto|en|zh-CN|...]",
        description: "Show or switch terminal display language live",
        arg: CommandArgSpec::new(CommandArgSource::Locales),
    },
    CommandSpec {
        name: "/plan",
        aliases: &[],
        args_hint: "",
        description: "Switch to plan mode",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/edit",
        aliases: &[],
        args_hint: "",
        description: "Switch to edit mode",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/auto",
        aliases: &[],
        args_hint: "",
        description: "Switch to auto chat mode",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/bg",
        aliases: &[],
        args_hint: "<task>",
        description: "Run a task as an agent child session",
        arg: FREE_TEXT_ARG,
    },
    CommandSpec {
        name: "/sessions",
        aliases: &[],
        args_hint: "[--daemon]",
        description: "List child TUI sessions (--daemon: the daemon's tasks)",
        arg: CommandArgSpec::new(CommandArgSource::Static(DAEMON_SCOPE_CANDIDATES)),
    },
    CommandSpec {
        name: "/shell",
        aliases: &[],
        args_hint: "<command>",
        description: "Run a command as a shell child session",
        arg: FREE_TEXT_ARG,
    },
    CommandSpec {
        name: "/pty",
        aliases: &[],
        args_hint: "<command>",
        description: "Open an interactive PTY shell",
        arg: FREE_TEXT_ARG,
    },
    CommandSpec {
        name: "/transcript",
        aliases: &[],
        args_hint: "",
        description: "Open the read-only transcript child TUI",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/diff",
        aliases: &[],
        args_hint: "[--cached]",
        description: "Open the read-only workspace diff child TUI",
        arg: CommandArgSpec::new(CommandArgSource::Static(DIFF_CANDIDATES)),
    },
    CommandSpec {
        name: "/attach",
        aliases: &[],
        args_hint: "<id>",
        description: "Show a child session's recent output",
        arg: CommandArgSpec::new(CommandArgSource::LiveSessions),
    },
    CommandSpec {
        name: "/logs",
        aliases: &[],
        args_hint: "<id>",
        description: "Dump a child session's buffered output",
        arg: CommandArgSpec::new(CommandArgSource::LiveSessions),
    },
    CommandSpec {
        name: "/steer",
        aliases: &[],
        args_hint: "[--daemon] <id> <msg>",
        description: "Send a steering instruction to a child session (--daemon: a daemon task)",
        arg: CommandArgSpec::with_static_options(CommandArgSource::LiveSessions, DAEMON_SCOPE_CANDIDATES),
    },
    CommandSpec {
        name: "/kill",
        aliases: &[],
        args_hint: "[--daemon] <id>",
        description: "Stop a child session (--daemon: a daemon task)",
        arg: CommandArgSpec::with_static_options(CommandArgSource::LiveSessions, DAEMON_SCOPE_CANDIDATES),
    },
    CommandSpec {
        name: "/detach",
        aliases: &[],
        args_hint: "",
        description: "Return focus to the main chat",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/approve",
        aliases: &[],
        args_hint: "<id>",
        description: "Approve a child session",
        arg: CommandArgSpec::new(CommandArgSource::LiveSessions),
    },
    CommandSpec {
        name: "/deny",
        aliases: &[],
        args_hint: "<id>",
        description: "Deny a child session",
        arg: CommandArgSpec::new(CommandArgSource::LiveSessions),
    },
    CommandSpec {
        name: "/quit",
        aliases: &["/exit"],
        args_hint: "",
        description: "Exit chat",
        arg: NO_ARG,
    },
];

#[must_use]
pub const fn command_specs() -> &'static [CommandSpec] {
    COMMAND_SPECS
}

#[must_use]
pub fn help_text() -> String {
    help_text_for_locale(crate::i18n::active_locale())
}

#[must_use]
pub fn help_text_for_locale(locale: crate::i18n::LocaleId) -> String {
    let mut out = crate::i18n::catalog::lookup(locale, "chat.cmd.help_header");
    for spec in command_specs() {
        out.push('\n');
        out.push_str(&format!(
            "  {:<24} {}",
            spec.usage(),
            spec.localized_description_in(locale)
        ));
    }
    out.push_str("\n\n");
    out.push_str(&crate::i18n::catalog::lookup(locale, "chat.cmd.help_input_prefixes"));
    out.push_str("\n\n");
    out.push_str(&crate::i18n::catalog::lookup(locale, "chat.cmd.help_history_footer"));
    #[cfg(feature = "terminal-tui")]
    out.push_str(&format!("\n\n{}", crate::chat::tui::key_help_text()));
    out
}

/// Dispatch a slash command. Returns `CommandResult`.
///
/// User-facing output is returned via `CommandResult::HandledWithOutput` —
/// never `println!`-ed — so the chat run loop can route it into the ratatui
/// state mirror. Raw mode swallows `\r` on bare `\n`, so any direct stdout
/// write from here would corrupt the visible TUI.
pub async fn dispatch(input: &str, ctx: &CommandContext<'_>) -> CommandResult {
    match input {
        "/help" => CommandResult::HandledWithOutput(help_text()),
        "/quit" | "/exit" => CommandResult::Quit,
        "/plan" => CommandResult::SetMode(ChatMode::Plan),
        "/edit" => CommandResult::SetMode(ChatMode::Edit),
        "/auto" => CommandResult::SetMode(ChatMode::Auto),
        "/tools" => CommandResult::HandledWithOutput(format_tools_feedback(ctx.tools_registry, "")),
        _ if input.starts_with("/tools ") => CommandResult::HandledWithOutput(format_tools_feedback(
            ctx.tools_registry,
            input["/tools ".len()..].trim(),
        )),
        "/mcp" => CommandResult::HandledWithOutput(mcp::format_mcp_from_tools_registry(ctx.tools_registry)),
        _ if input.starts_with("/mcp ") => {
            let rest = input.strip_prefix("/mcp").unwrap_or_default().trim();
            if rest.is_empty() {
                CommandResult::HandledWithOutput(mcp::format_mcp_from_tools_registry(ctx.tools_registry))
            } else {
                CommandResult::HandledWithOutput(crate::i18n::tr("chat.cmd.mcp_usage"))
            }
        }
        _ if project::is_project_command(input) => {
            CommandResult::HandledWithOutput(crate::i18n::tr("chat.project.usage"))
        }
        _ if aware::is_aware_command(input) => CommandResult::HandledWithOutput(crate::i18n::tr("chat.aware.usage")),
        _ if status::is_status_command(input) => match status::parse_status_slash_command(input) {
            Some(status::StatusSlashCommand::Show) => {
                CommandResult::HandledWithOutput(status::format_status_from_command_context(ctx))
            }
            _ => CommandResult::HandledWithOutput(crate::i18n::tr("chat.cmd.status_usage")),
        },
        "/cost" => CommandResult::HandledWithOutput(format_cost_feedback(ctx.chat_session)),
        "/workers" | "/workers status" => CommandResult::HandledWithOutput(crate::i18n::tr("chat.cmd.workers_none")),
        "/queue" | "/queue status" => CommandResult::HandledWithOutput(crate::i18n::tr("chat.cmd.queue_empty")),
        "/model" => CommandResult::HandledWithOutput(super::model_commands::format_model_feedback(
            ctx.provider_name,
            ctx.model_name,
        )),
        "/mouse" => CommandResult::HandledWithOutput(
            "Mouse capture toggle is only available in interactive TUI mode.".to_string(),
        ),
        _ if input.starts_with("/mouse ") => {
            let arg = input.strip_prefix("/mouse").unwrap_or_default().trim();
            if arg.is_empty()
                || arg.eq_ignore_ascii_case("native")
                || arg.eq_ignore_ascii_case("app")
                || arg.eq_ignore_ascii_case("on")
                || arg.eq_ignore_ascii_case("off")
            {
                CommandResult::HandledWithOutput(
                    "Mouse capture toggle is only available in interactive TUI mode.".to_string(),
                )
            } else {
                CommandResult::HandledWithOutput("Usage: /mouse [native|app]  (or press Alt+M to toggle)".to_string())
            }
        }
        "/level" => CommandResult::HandledWithOutput(crate::i18n::tr("chat.cmd.level_usage")),
        "/provider" => {
            let provider = crate::providers::redact_endpoint_userinfo(ctx.provider_name);
            CommandResult::HandledWithOutput(crate::i18n::tr_args(
                "chat.cmd.provider_current",
                &[("provider", provider.as_ref())],
            ))
        }
        "/resume" => CommandResult::ResumeAction(ResumeCommand::List),
        _ if input.starts_with("/resume ") => {
            let raw = input["/resume ".len()..].trim();
            if raw.is_empty() {
                CommandResult::ResumeAction(ResumeCommand::List)
            } else if raw.eq_ignore_ascii_case("last") {
                CommandResult::ResumeAction(ResumeCommand::Last)
            } else {
                CommandResult::ResumeAction(ResumeCommand::Id(raw.to_string()))
            }
        }
        "/branch" => CommandResult::HistoryAction(HistoryCommand::BranchList),
        _ if input.starts_with("/branch ") => {
            let raw = input["/branch ".len()..].trim();
            if raw.is_empty() {
                CommandResult::HistoryAction(HistoryCommand::BranchList)
            } else {
                CommandResult::HistoryAction(HistoryCommand::Branch(raw.to_string()))
            }
        }
        "/rewind" => CommandResult::HistoryAction(HistoryCommand::Rewind(String::new())),
        _ if input.starts_with("/rewind ") => {
            let raw = input["/rewind ".len()..].trim();
            CommandResult::HistoryAction(HistoryCommand::Rewind(raw.to_string()))
        }
        "/apply" => CommandResult::ApplyAction(ApplyCommand::Latest),
        _ if input.starts_with("/apply ") => {
            let raw = input["/apply ".len()..].trim();
            match raw.parse::<usize>() {
                Ok(index) if index > 0 => CommandResult::ApplyAction(ApplyCommand::Index(index)),
                _ => CommandResult::HandledWithOutput(crate::i18n::tr("chat.cmd.apply_usage")),
            }
        }
        _ if input.starts_with("/model ") => {
            // BUG-07: `/model <name>` is intercepted in the chat run loop (it
            // needs to mutate the live model slot + main-loop state), so this
            // arm is normally unreachable. Kept as a correct fallback for any
            // caller that routes through `dispatch` directly (e.g. tests).
            let new_model = input["/model ".len()..].trim();
            CommandResult::HandledWithOutput(crate::i18n::tr_args(
                "chat.cmd.model_switching",
                &[("model", new_model)],
            ))
        }
        _ if input.starts_with("/provider ") => {
            // Bug #3: `/provider <name> [model]` is intercepted in the chat run loop
            // (it must rebuild the provider instance + mutate the live provider/model
            // slots), so this arm is normally unreachable. Kept as a correct fallback
            // for any caller that routes through `dispatch` directly (e.g. tests).
            let new_provider = input["/provider ".len()..]
                .split_whitespace()
                .next()
                .unwrap_or_default();
            let redacted = crate::providers::redact_endpoint_userinfo(new_provider);
            CommandResult::HandledWithOutput(crate::i18n::tr_args(
                "chat.cmd.provider_switching",
                &[("provider", redacted.as_ref())],
            ))
        }
        "/memory" => CommandResult::HandledWithOutput(crate::i18n::tr("chat.cmd.memory_usage")),
        _ if input.starts_with("/memory ") => {
            let query = input.strip_prefix("/memory ").unwrap_or_default().trim();
            if query.is_empty() {
                return CommandResult::HandledWithOutput(crate::i18n::tr("chat.cmd.memory_usage"));
            }
            let recalled = ctx.mem.recall(query, 5, None).await.map(|mut entries| {
                entries.retain(|entry| !crate::memory::is_ramflux_scoped_key(&entry.key));
                entries
            });
            let out = match recalled {
                Ok(entries) if entries.is_empty() => crate::i18n::tr_args("chat.cmd.memory_empty", &[("query", query)]),
                Ok(entries) => {
                    let mut s = format!(
                        "{}\n",
                        crate::i18n::tr_args("chat.cmd.memory_results", &[("query", query)])
                    );
                    for entry in &entries {
                        let score = entry.score.map(|sc| format!(" ({sc:.2})")).unwrap_or_default();
                        let preview = if entry.content.chars().count() > 80 {
                            format!("{}...", entry.content.chars().take(80).collect::<String>())
                        } else {
                            entry.content.clone()
                        };
                        s.push_str(&format!("  [{}{score}] {preview}\n", entry.key));
                    }
                    s
                }
                Err(e) => {
                    let err = e.to_string();
                    crate::i18n::tr_args("chat.cmd.memory_error", &[("error", &err)])
                }
            };
            CommandResult::HandledWithOutput(out)
        }
        _ if input.starts_with("/export") => {
            let format = input.strip_prefix("/export").unwrap_or_default().trim();
            let format = if format.is_empty() { "md" } else { format };
            let out = match export_session(ctx.chat_session, format) {
                Ok(path) => crate::i18n::tr_args("chat.cmd.export_done", &[("path", &path)]),
                Err(e) => {
                    let err = e.to_string();
                    crate::i18n::tr_args("chat.cmd.export_failed", &[("error", &err)])
                }
            };
            CommandResult::HandledWithOutput(out)
        }
        "/theme" => CommandResult::HandledWithOutput(crate::ui_theme::format_theme_list()),
        _ if input.starts_with("/theme ") => {
            let requested = input.strip_prefix("/theme").unwrap_or_default().trim();
            crate::ui_theme::ThemeId::parse(requested).map_or_else(
                || {
                    CommandResult::HandledWithOutput(format!(
                        "{}\n{}",
                        crate::i18n::tr_args("chat.theme.unknown", &[("input", requested)]),
                        crate::ui_theme::format_theme_list()
                    ))
                },
                |theme| {
                    let saved = crate::ui_theme::set_and_persist_theme(theme);
                    let suffix = if saved {
                        crate::i18n::tr("chat.lang.saved_suffix")
                    } else {
                        String::new()
                    };
                    CommandResult::HandledWithOutput(crate::i18n::tr_args(
                        "chat.theme.switched",
                        &[
                            ("theme", theme.name()),
                            ("description", theme.description()),
                            ("saved", &suffix),
                        ],
                    ))
                },
            )
        }
        "/lang" | "/language" => CommandResult::HandledWithOutput(crate::i18n::format_locale_list()),
        _ if input.starts_with("/lang ") || input.starts_with("/language ") => {
            let requested = input
                .strip_prefix("/language")
                .or_else(|| input.strip_prefix("/lang"))
                .unwrap_or_default()
                .trim();
            crate::i18n::parse_selection(requested).map_or_else(
                || {
                    CommandResult::HandledWithOutput(format!(
                        "{}\n{}",
                        crate::i18n::tr_args("chat.lang.unknown", &[("input", requested)]),
                        crate::i18n::format_locale_list()
                    ))
                },
                |selection| {
                    let saved = crate::i18n::set_and_persist_locale(selection);
                    let active = crate::i18n::active_locale();
                    let name = match selection {
                        crate::i18n::LocaleSelection::FollowSystem => format!(
                            "{} ({})",
                            crate::i18n::tr("chat.lang.follow_system"),
                            crate::i18n::locale_endonym(active)
                        ),
                        crate::i18n::LocaleSelection::Explicit(id) => crate::i18n::locale_endonym(id),
                    };
                    let suffix = if saved {
                        crate::i18n::tr("chat.lang.saved_suffix")
                    } else {
                        String::new()
                    };
                    CommandResult::HandledWithOutput(crate::i18n::tr_args(
                        "chat.lang.switched",
                        &[("locale", active.tag()), ("name", &name), ("saved", &suffix)],
                    ))
                },
            )
        }
        // Session runtime commands (/bg, /sessions, /kill, …). MUST come before
        // the generic unknown-slash fallback so they are not swallowed as
        // "unknown command". Parsing only here; execution happens in the chat
        // main loop (it owns the mutable session runtime state).
        _ if super::sessions::parse_session_command(input).is_some() => {
            // The guard already confirmed `Some`; on the (unreachable) `None`
            // path fall through safely rather than panic.
            super::sessions::parse_session_command(input)
                .map_or(CommandResult::NotACommand, CommandResult::SessionAction)
        }
        _ if input.starts_with('/') => {
            CommandResult::HandledWithOutput(crate::i18n::tr_args("chat.cmd.unknown", &[("input", input)]))
        }
        _ => CommandResult::NotACommand,
    }
}

pub(crate) fn format_cost_feedback(chat_session: &session::ChatSession) -> String {
    let summary = chat_session.token_usage_summary();
    let total_prefix = if summary.has_estimates() { "~" } else { "" };
    let cost = session::format_session_cost(summary);

    let cache_detail = if summary.cache_creation_input_tokens > 0 || summary.cache_read_input_tokens > 0 {
        let write = session::format_token_count_compact(summary.cache_creation_input_tokens);
        let read = session::format_token_count_compact(summary.cache_read_input_tokens);
        crate::i18n::tr_args("chat.cmd.cost_cache_detail", &[("write", &write), ("read", &read)])
    } else {
        String::new()
    };

    let turns = chat_session.turn_count().to_string();
    let metered = summary.request_count.to_string();
    let prompt = session::format_token_count_compact(summary.prompt_tokens);
    let completion = session::format_token_count_compact(summary.completion_tokens);
    let total = format!(
        "{total_prefix}{}",
        session::format_token_count_compact(summary.total_tokens)
    );
    let real = session::format_token_count_compact(summary.reported_tokens);
    let est = session::format_token_count_compact(summary.estimated_tokens);
    crate::i18n::tr_args(
        "chat.cmd.cost_report",
        &[
            ("turns", &turns),
            ("metered", &metered),
            ("prompt", &prompt),
            ("completion", &completion),
            ("total", &total),
            ("real", &real),
            ("est", &est),
            ("cost", &cost),
            ("cache", &cache_detail),
        ],
    )
}

/// Longest summary shown per tool in the compact `/tools` list, in terminal columns.
const TOOL_SUMMARY_MAX_COLUMNS: usize = 72;
/// Widest name column of the compact `/tools` list.
const TOOL_NAME_PAD_MAX: usize = 24;

#[cfg(feature = "terminal-tui")]
fn char_columns(c: char) -> usize {
    unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)
}

/// Without the terminal UI the width table is not linked: count CJK, kana,
/// hangul, fullwidth forms and emoji as two columns, everything else as one.
#[cfg(not(feature = "terminal-tui"))]
fn char_columns(c: char) -> usize {
    match u32::from(c) {
        0x0300..=0x036F | 0x200B..=0x200F | 0xFE00..=0xFE0F => 0,
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1FAFF
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

fn text_columns(text: &str) -> usize {
    text.chars().map(char_columns).sum()
}

/// Display-time summary of a tool description: its first sentence, whitespace
/// collapsed, at most [`TOOL_SUMMARY_MAX_COLUMNS`] columns with a trailing `…`
/// when cut. The description itself (the model-facing text) is not changed.
fn tool_summary(description: &str) -> String {
    let text = description.trim_start();
    let mut end = text.len();
    for (index, c) in text.char_indices() {
        let rest = &text[index + c.len_utf8()..];
        let sentence_end = match c {
            '\n' => true,
            // Ideographic full stop (code point 0x3002).
            _ if u32::from(c) == 0x3002 => true,
            '.' => rest.starts_with(' ') || rest.starts_with('\n') || rest.starts_with('\r'),
            _ => false,
        };
        if sentence_end {
            end = if c == '\n' { index } else { index + c.len_utf8() };
            break;
        }
    }
    let collapsed = text[..end].split_whitespace().collect::<Vec<_>>().join(" ");
    if text_columns(&collapsed) <= TOOL_SUMMARY_MAX_COLUMNS {
        return collapsed;
    }
    let mut out = String::new();
    let mut columns = 0;
    for c in collapsed.chars() {
        let width = char_columns(c);
        if columns + width > TOOL_SUMMARY_MAX_COLUMNS - 1 {
            break;
        }
        columns += width;
        out.push(c);
    }
    out.push('\u{2026}');
    out
}

fn format_tools_feedback(tools_registry: &[Box<dyn Tool>], name: &str) -> String {
    let catalog = crate::tools::ToolCatalog::from_boxed_registry(tools_registry);
    if !name.is_empty() {
        return catalog
            .descriptors()
            .iter()
            .find(|d| d.public_name == name)
            .map_or_else(
                || crate::i18n::tr_args("chat.cmd.tools_unknown", &[("name", name)]),
                |descriptor| {
                    format!(
                        "  {:<20} {} [{}: {}]\n",
                        descriptor.public_name,
                        descriptor.description,
                        descriptor.availability.level.label(),
                        descriptor.availability.reason,
                    )
                },
            );
    }
    let pad = catalog
        .descriptors()
        .iter()
        .map(|d| text_columns(&d.public_name))
        .max()
        .unwrap_or(0)
        .min(TOOL_NAME_PAD_MAX);
    let count = catalog.descriptors().len().to_string();
    let mut out = format!(
        "{}\n",
        crate::i18n::tr_args("chat.cmd.tools_header", &[("count", &count)])
    );
    for descriptor in catalog.descriptors() {
        let summary = tool_summary(&descriptor.description);
        let gap = pad.saturating_sub(text_columns(&descriptor.public_name)) + 2;
        out.push_str("  ");
        out.push_str(&descriptor.public_name);
        if !summary.is_empty() {
            out.push_str(&" ".repeat(gap));
            out.push_str(&summary);
        }
        out.push('\n');
    }
    out.push_str(&crate::i18n::tr("chat.cmd.tools_footer"));
    out.push('\n');
    out
}

/// Export a chat session to a file (Markdown or JSON).
fn export_session(session: &session::ChatSession, format: &str) -> Result<String> {
    let mut safe_session = super::sanitize::sanitize_session_content(session);
    // An export leaves the machine; a `custom:` URL may carry `user:password@`.
    if let std::borrow::Cow::Owned(provider) = crate::providers::redact_endpoint_userinfo(&safe_session.provider) {
        safe_session.provider = provider;
    }
    let session = &safe_session;
    let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
    let ext = match format {
        "json" => "json",
        _ => "md",
    };
    let filename = format!("prx_chat_{timestamp}.{ext}");

    let content = match format {
        "json" => export_session_json(session)?,
        _ => {
            let mut md = String::new();
            let title = if session.title.is_empty() {
                crate::i18n::tr("chat.cmd.export_md_title")
            } else {
                session.title.clone()
            };
            md.push_str(&format!("# {title}\n\n"));
            let date = session.created_at.format("%Y-%m-%d %H:%M").to_string();
            md.push_str(&crate::i18n::tr_args(
                "chat.cmd.export_md_meta",
                &[
                    ("provider", &session.provider),
                    ("model", &session.model),
                    ("date", &date),
                ],
            ));
            md.push_str("\n\n");
            if let Some(usage_line) = format_export_usage_line(session) {
                md.push_str(&usage_line);
                md.push_str("\n\n");
            }
            md.push_str("---\n\n");
            let you_label = crate::i18n::tr("chat.cmd.export_md_you");
            for turn in &session.turns {
                match turn.role.as_str() {
                    "user" => {
                        md.push_str(&format!("**{you_label}**: {}\n\n", turn.content));
                    }
                    "assistant" => {
                        md.push_str(&format!("**PRX**: {}\n\n", turn.content));
                    }
                    _ => {
                        md.push_str(&format!("*{}*: {}\n\n", turn.role, turn.content));
                    }
                }
            }
            md
        }
    };

    std::fs::write(&filename, &content).map_err(|e| anyhow::anyhow!("write {filename}: {e}"))?;
    Ok(filename)
}

#[derive(Debug, Serialize)]
struct ExportUsageMetadata {
    totals: ExportUsageTotals,
    turns: Vec<ExportTurnUsage>,
    records: Vec<session::MainSessionTokenUsageRecord>,
}

#[derive(Debug, Serialize)]
struct ExportUsageTotals {
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    cache_creation_input_tokens: u64,
    cache_read_input_tokens: u64,
    real_tokens: u64,
    estimated_tokens: u64,
    request_count: u64,
    cost_usd: Option<f64>,
    cost_unknown: bool,
}

#[derive(Debug, Serialize)]
struct ExportTurnUsage {
    request_index: usize,
    turn_index: Option<usize>,
    role: &'static str,
    provider: String,
    model: String,
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    cache_creation_input_tokens: u64,
    cache_read_input_tokens: u64,
    source: crate::llm::route_decision::TokenUsageSource,
    cost_usd: Option<f64>,
}

fn export_usage_metadata(session: &session::ChatSession) -> ExportUsageMetadata {
    let summary = session.token_usage_summary();
    let assistant_turns = session
        .turns
        .iter()
        .enumerate()
        .filter_map(|(index, turn)| (turn.role == "assistant").then_some(index))
        .collect::<Vec<_>>();
    let turns = session
        .token_usage_records
        .iter()
        .enumerate()
        .map(|(request_index, record)| ExportTurnUsage {
            request_index,
            turn_index: assistant_turns.get(request_index).copied(),
            role: "assistant",
            provider: record.provider.clone(),
            model: record.model.clone(),
            prompt_tokens: record.prompt_tokens,
            completion_tokens: record.completion_tokens,
            total_tokens: record.total_tokens,
            cache_creation_input_tokens: record.cache_creation_input_tokens,
            cache_read_input_tokens: record.cache_read_input_tokens,
            source: record.source,
            cost_usd: record.cost_usd,
        })
        .collect();

    ExportUsageMetadata {
        totals: ExportUsageTotals {
            prompt_tokens: summary.prompt_tokens,
            completion_tokens: summary.completion_tokens,
            total_tokens: summary.total_tokens,
            cache_creation_input_tokens: summary.cache_creation_input_tokens,
            cache_read_input_tokens: summary.cache_read_input_tokens,
            real_tokens: summary.reported_tokens,
            estimated_tokens: summary.estimated_tokens,
            request_count: summary.request_count,
            cost_usd: (!summary.cost_is_unknown()).then_some(summary.known_cost_usd),
            cost_unknown: summary.cost_is_unknown(),
        },
        turns,
        records: session.token_usage_records.clone(),
    }
}

fn export_session_json(session: &session::ChatSession) -> Result<String> {
    let mut value = serde_json::to_value(session).map_err(|e| anyhow::anyhow!("JSON serialize: {e}"))?;
    let usage =
        serde_json::to_value(export_usage_metadata(session)).map_err(|e| anyhow::anyhow!("usage serialize: {e}"))?;
    // An export carries the typed text of each turn, not what was put around it.
    if let Some(turns) = value.get_mut("turns").and_then(serde_json::Value::as_array_mut) {
        for evidence in turns.iter_mut().filter_map(|turn| turn.get_mut("tool_evidence")) {
            if let Some(evidence) = evidence.as_object_mut() {
                evidence.remove("sent");
            }
        }
    }
    let Some(object) = value.as_object_mut() else {
        anyhow::bail!("session JSON root was not an object");
    };
    object.insert("usage".to_string(), usage);
    serde_json::to_string(&value).map_err(|e| anyhow::anyhow!("JSON serialize: {e}"))
}

fn format_export_usage_line(session: &session::ChatSession) -> Option<String> {
    let summary = session.token_usage_summary();
    if !summary.has_usage() {
        return None;
    }
    let prefix = if summary.has_estimates() { "~" } else { "" };
    let cost = session::format_session_cost(summary);
    let total = format!("{prefix}{}", session::format_token_count_compact(summary.total_tokens));
    let real = session::format_token_count_compact(summary.reported_tokens);
    let est = session::format_token_count_compact(summary.estimated_tokens);
    Some(crate::i18n::tr_args(
        "chat.cmd.export_md_usage",
        &[("total", &total), ("real", &real), ("est", &est), ("cost", &cost)],
    ))
}

#[cfg(test)]
mod mode_tests;
