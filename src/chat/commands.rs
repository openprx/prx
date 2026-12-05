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

pub mod msg;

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
    pub fn localized_description(self) -> String {
        let key = match self.name {
            "/msg" => "chat.cmd.desc.msg",
            "/help" => "chat.cmd.desc.help",
            "/clear" => "chat.cmd.desc.clear",
            "/new" => "chat.cmd.desc.new",
            "/model" => "chat.cmd.desc.model",
            "/level" => "chat.cmd.desc.level",
            "/provider" => "chat.cmd.desc.provider",
            "/tools" => "chat.cmd.desc.tools",
            "/memory" => "chat.cmd.desc.memory",
            "/resume" => "chat.cmd.desc.resume",
            "/branch" => "chat.cmd.desc.branch",
            "/rewind" => "chat.cmd.desc.rewind",
            "/apply" => "chat.cmd.desc.apply",
            "/cost" => "chat.cmd.desc.cost",
            "/workers" => "chat.cmd.desc.workers",
            "/compact" => "chat.cmd.desc.compact",
            "/export" => "chat.cmd.desc.export",
            "/copy" => "chat.cmd.desc.copy",
            "/theme" => "chat.theme.description",
            "/lang" => "chat.lang.description",
            "/plan" => "chat.cmd.desc.plan",
            "/edit" => "chat.cmd.desc.edit",
            "/auto" => "chat.cmd.desc.auto",
            "/bg" => "chat.cmd.desc.bg",
            "/sessions" => "chat.cmd.desc.sessions",
            "/shell" => "chat.cmd.desc.shell",
            "/pty" => "chat.cmd.desc.pty",
            "/transcript" => "chat.cmd.desc.transcript",
            "/diff" => "chat.cmd.desc.diff",
            "/attach" => "chat.cmd.desc.attach",
            "/logs" => "chat.cmd.desc.logs",
            "/steer" => "chat.cmd.desc.steer",
            "/kill" => "chat.cmd.desc.kill",
            "/detach" => "chat.cmd.desc.detach",
            "/approve" => "chat.cmd.desc.approve",
            "/deny" => "chat.cmd.desc.deny",
            "/quit" => "chat.cmd.desc.quit",
            _ => return self.description.to_string(),
        };
        crate::i18n::tr(key)
    }
}

impl CommandArgCandidate {
    #[must_use]
    pub fn localized_description(self) -> String {
        let key = match self.value {
            "md" => "chat.cmd.arg.export_md",
            "json" => "chat.cmd.arg.export_json",
            "--cached" => "chat.cmd.arg.diff_cached",
            "--daemon" => "chat.cmd.arg.daemon_scope",
            "low" => "chat.cmd.arg.level_low",
            "medium" => "chat.cmd.arg.level_medium",
            "high" => "chat.cmd.arg.level_high",
            _ => return self.description.to_string(),
        };
        crate::i18n::tr(key)
    }
}

const NO_ARG: CommandArgSpec = CommandArgSpec {
    source: CommandArgSource::None,
};

const FREE_TEXT_ARG: CommandArgSpec = CommandArgSpec {
    source: CommandArgSource::FreeText,
};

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
        arg: CommandArgSpec {
            source: CommandArgSource::CurrentProviderModels,
        },
    },
    CommandSpec {
        name: "/level",
        aliases: &[],
        args_hint: "<low|medium|high>",
        description: "Choose a model level for this session",
        arg: CommandArgSpec {
            source: CommandArgSource::Static(&[
                CommandArgCandidate {
                    value: "low",
                    description: "Use the model's low level",
                },
                CommandArgCandidate {
                    value: "medium",
                    description: "Use the model's medium level",
                },
                CommandArgCandidate {
                    value: "high",
                    description: "Use the model's high level",
                },
            ]),
        },
    },
    CommandSpec {
        name: "/provider",
        aliases: &[],
        args_hint: "[name [model]]",
        description: "Show or hot-switch provider",
        arg: CommandArgSpec {
            source: CommandArgSource::Providers,
        },
    },
    CommandSpec {
        name: "/tools",
        aliases: &[],
        args_hint: "[name]",
        description: "List tools, or show one tool in full",
        arg: FREE_TEXT_ARG,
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
        arg: CommandArgSpec {
            source: CommandArgSource::SavedSessions,
        },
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
        name: "/cost",
        aliases: &[],
        args_hint: "",
        description: "Show token usage estimate",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/workers",
        aliases: &[],
        args_hint: "",
        description: "Show main provider worker status",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/compact",
        aliases: &[],
        args_hint: "",
        description: "Compact conversation context",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/export",
        aliases: &[],
        args_hint: "[md|json]",
        description: "Export conversation transcript",
        arg: CommandArgSpec {
            source: CommandArgSource::Static(EXPORT_CANDIDATES),
        },
    },
    CommandSpec {
        name: "/copy",
        aliases: &[],
        args_hint: "[latest|N]",
        description: "Copy latest or Nth previous assistant reply",
        arg: NO_ARG,
    },
    CommandSpec {
        name: "/theme",
        aliases: &[],
        args_hint: "[jade|cyber|amber|crimson|mono]",
        description: "Show or switch terminal color theme live",
        arg: CommandArgSpec {
            source: CommandArgSource::Themes,
        },
    },
    CommandSpec {
        name: "/lang",
        aliases: &["/language"],
        args_hint: "[auto|en|zh-CN|...]",
        description: "Show or switch terminal display language live",
        arg: CommandArgSpec {
            source: CommandArgSource::Locales,
        },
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
        arg: CommandArgSpec {
            source: CommandArgSource::Static(DAEMON_SCOPE_CANDIDATES),
        },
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
        arg: CommandArgSpec {
            source: CommandArgSource::Static(DIFF_CANDIDATES),
        },
    },
    CommandSpec {
        name: "/attach",
        aliases: &[],
        args_hint: "<id>",
        description: "Show a child session's recent output",
        arg: CommandArgSpec {
            source: CommandArgSource::LiveSessions,
        },
    },
    CommandSpec {
        name: "/logs",
        aliases: &[],
        args_hint: "<id>",
        description: "Dump a child session's buffered output",
        arg: CommandArgSpec {
            source: CommandArgSource::LiveSessions,
        },
    },
    CommandSpec {
        name: "/steer",
        aliases: &[],
        args_hint: "[--daemon] <id> <msg>",
        description: "Send a steering instruction to a child session (--daemon: a daemon task)",
        arg: CommandArgSpec {
            source: CommandArgSource::LiveSessions,
        },
    },
    CommandSpec {
        name: "/kill",
        aliases: &[],
        args_hint: "[--daemon] <id>",
        description: "Stop a child session (--daemon: a daemon task)",
        arg: CommandArgSpec {
            source: CommandArgSource::LiveSessions,
        },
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
        arg: CommandArgSpec {
            source: CommandArgSource::LiveSessions,
        },
    },
    CommandSpec {
        name: "/deny",
        aliases: &[],
        args_hint: "<id>",
        description: "Deny a child session",
        arg: CommandArgSpec {
            source: CommandArgSource::LiveSessions,
        },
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
    let mut out = crate::i18n::tr("chat.cmd.help_header");
    for spec in command_specs() {
        out.push('\n');
        out.push_str(&format!("  {:<24} {}", spec.usage(), spec.localized_description()));
    }
    out.push_str("\n\n");
    out.push_str(&crate::i18n::tr("chat.cmd.help_history_footer"));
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
        "/cost" => CommandResult::HandledWithOutput(format_cost_feedback(ctx.chat_session)),
        "/workers" => CommandResult::HandledWithOutput(crate::i18n::tr("chat.cmd.workers_none")),
        "/model" => CommandResult::HandledWithOutput(format_model_feedback(ctx.provider_name, ctx.model_name)),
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
        _ if input.starts_with("/memory ") => {
            let query = input["/memory ".len()..].trim();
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

fn format_model_feedback(provider_name: &str, model_name: &str) -> String {
    let mut feedback = crate::i18n::tr_args("chat.cmd.model_current", &[("model", model_name)]);
    if let Ok(release) = crate::providers::catalog::ReleaseCatalog::embedded_ref() {
        let mut models = release.listed_models(provider_name);
        models.sort_by_key(|model| !model.is_active());
        if !models.is_empty() {
            let names = models.iter().map(|model| model.api_model.as_str()).collect::<Vec<_>>();
            let provider = crate::providers::redact_endpoint_userinfo(provider_name);
            feedback.push_str(&format!("\nAvailable ({provider}): {}", names.join(", ")));
        }
    }
    feedback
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
mod mode_tests {
    //! Parser-level coverage for `/plan` `/edit` `/auto`. The full dispatch
    //! path needs a `CommandContext` (tools registry + memory backend) so
    //! these tests exercise the pure mode-classification helpers, plus a
    //! pattern-match shim that mirrors what `dispatch` returns for the three
    //! mode-switching commands.
    use super::CommandContext;
    use super::{ChatMode, CommandResult, ResumeCommand};
    use crate::memory::NoneMemory;
    use crate::tools::Tool;
    #[cfg(feature = "terminal-tui")]
    use crate::tools::ToolResult;
    #[cfg(feature = "terminal-tui")]
    use async_trait::async_trait;
    use parking_lot::Mutex;
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    #[cfg(feature = "terminal-tui")]
    struct TestTool;

    struct TestCwdGuard {
        original: PathBuf,
    }

    impl Drop for TestCwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.original);
        }
    }

    fn export_session_body_in_unique_tempdir(session: &crate::chat::session::ChatSession, format: &str) -> String {
        static EXPORT_TEST_CWD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        let _lock = EXPORT_TEST_CWD_LOCK.get_or_init(|| Mutex::new(())).lock();
        let tempdir = tempfile::tempdir().expect("test: temp export dir should be created");
        let original = std::env::current_dir().expect("test: current dir should be readable");
        std::env::set_current_dir(tempdir.path()).expect("test: temp export dir should become cwd");
        let _cwd_guard = TestCwdGuard { original };

        let path = super::export_session(session, format).expect("test: export should succeed");
        std::fs::read_to_string(&path).expect("test: exported file should be readable")
    }

    #[cfg(feature = "terminal-tui")]
    #[async_trait]
    impl Tool for TestTool {
        fn name(&self) -> &str {
            "test_tool"
        }

        fn description(&self) -> &str {
            "Test tool description"
        }

        fn parameters_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}})
        }

        async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolResult> {
            Ok(ToolResult {
                success: true,
                output: String::new(),
                error: None,
            })
        }
    }

    fn command_output(result: CommandResult) -> String {
        match result {
            CommandResult::HandledWithOutput(text) => text,
            _ => panic!("expected slash command to produce user-visible output"),
        }
    }

    #[cfg(feature = "terminal-tui")]
    fn assert_system_message_added(text: String, expected: &str) {
        use crate::chat::action::Action;
        use crate::chat::state::ChatState;
        use crate::chat::tui::ConversationLine;
        use std::sync::Arc;
        use tokio_util::sync::CancellationToken;

        let mut state = ChatState::new(Arc::from("provider"), Arc::from("model"), CancellationToken::new());
        let _ = state.reduce(Action::SystemMessageAdded { text });
        assert!(
            state
                .ui
                .conversation_lines
                .iter()
                .any(|line| matches!(line, ConversationLine::System { content } if content.contains(expected))),
            "SystemMessageAdded should render expected slash feedback"
        );
    }

    /// Pure classification helper mirroring the `dispatch` match arms for the
    /// mode-switching commands. Returns `Some(mode)` for `/plan|/edit|/auto`,
    /// `None` otherwise. Keeps the test independent of async `dispatch`
    /// machinery (memory backend, tools registry).
    fn classify_mode_command(input: &str) -> Option<ChatMode> {
        match input {
            "/plan" => Some(ChatMode::Plan),
            "/edit" => Some(ChatMode::Edit),
            "/auto" => Some(ChatMode::Auto),
            _ => None,
        }
    }

    #[test]
    fn plan_command_parses_to_plan_mode() {
        assert_eq!(classify_mode_command("/plan"), Some(ChatMode::Plan));
    }

    #[test]
    fn edit_command_parses_to_edit_mode() {
        assert_eq!(classify_mode_command("/edit"), Some(ChatMode::Edit));
    }

    #[test]
    fn auto_command_parses_to_auto_mode() {
        assert_eq!(classify_mode_command("/auto"), Some(ChatMode::Auto));
    }

    #[test]
    fn unknown_slash_command_does_not_match_mode() {
        assert_eq!(classify_mode_command("/banana"), None);
        assert_eq!(classify_mode_command("/help"), None);
        assert_eq!(classify_mode_command("/planz"), None);
        assert_eq!(classify_mode_command(""), None);
    }

    #[test]
    fn default_mode_is_edit() {
        assert_eq!(ChatMode::default(), ChatMode::Edit);
    }

    #[test]
    fn mode_labels_are_stable() {
        assert_eq!(ChatMode::Plan.label(), "plan");
        assert_eq!(ChatMode::Edit.label(), "edit");
        assert_eq!(ChatMode::Auto.label(), "auto");
    }

    #[test]
    fn only_plan_intercepts_writes() {
        assert!(ChatMode::Plan.intercepts_writes());
        assert!(!ChatMode::Edit.intercepts_writes());
        assert!(!ChatMode::Auto.intercepts_writes());
    }

    /// Guard: ensure `CommandResult::SetMode` is publicly constructible — this
    /// prevents accidental loss of the variant during future refactors.
    #[test]
    fn set_mode_variant_is_constructible() {
        let r = CommandResult::SetMode(ChatMode::Plan);
        match r {
            CommandResult::SetMode(m) => assert_eq!(m, ChatMode::Plan),
            _ => panic!("expected SetMode variant"),
        }
    }

    /// Guard: ensure `CommandResult::HandledWithOutput` survives future
    /// refactors. The P3 chat TUI rearch depends on this variant existing
    /// so command output gets routed through the ratatui mirror instead of
    /// raw `println!` (which corrupts the alt-screen under raw mode — see
    /// `chat-tui-rootcause-2026-05-13.md` root cause B).
    #[test]
    fn handled_with_output_variant_is_constructible() {
        let r = CommandResult::HandledWithOutput("hello".to_string());
        match r {
            CommandResult::HandledWithOutput(s) => assert_eq!(s, "hello"),
            _ => panic!("expected HandledWithOutput variant"),
        }
    }

    #[test]
    fn command_registry_covers_all_known_parser_commands() {
        let mut commands = BTreeSet::new();
        for spec in super::command_specs() {
            assert!(commands.insert(spec.name), "duplicate command spec: {}", spec.name);
            for alias in spec.aliases {
                assert!(commands.insert(*alias), "duplicate command alias: {alias}");
            }
        }
        for cmd in [
            "/help",
            "/quit",
            "/exit",
            "/plan",
            "/edit",
            "/auto",
            "/tools",
            "/cost",
            "/workers",
            "/model",
            "/provider",
            "/resume",
            "/branch",
            "/rewind",
            "/apply",
            "/memory",
            "/export",
            "/copy",
            "/theme",
            "/lang",
            "/language",
            "/clear",
            "/new",
            "/compact",
            "/bg",
            "/sessions",
            "/shell",
            "/pty",
            "/transcript",
            "/diff",
            "/attach",
            "/logs",
            "/steer",
            "/kill",
            "/detach",
            "/approve",
            "/deny",
        ] {
            assert!(commands.contains(cmd), "registry must list parser command {cmd}");
        }
    }

    #[test]
    fn help_text_is_generated_from_command_registry() {
        let help = super::help_text();
        for spec in super::command_specs() {
            assert!(help.contains(spec.name), "/help must list {}: {help}", spec.name);
            assert!(
                help.contains(spec.description),
                "/help must include description for {}: {help}",
                spec.name
            );
            for alias in spec.aliases {
                assert!(help.contains(alias), "/help must list alias {alias}: {help}");
            }
        }
        assert!(help.contains("/theme"), "drift regression: /theme must be in help");
        assert!(help.contains("/approve"), "drift regression: /approve must be in help");
        assert!(help.contains("/deny"), "drift regression: /deny must be in help");
        assert!(
            help.contains("History view & copy"),
            "help must explain history viewing and copy options: {help}"
        );
        assert!(
            help.contains("mouse wheel")
                && help.contains("Drag across transcript rows")
                && help.contains("prx chat --plain")
                && help.contains("/copy latest|N")
                && help.contains("/export md|json"),
            "help must mention mouse scrolling, drag selection, plain mode, /copy, and /export: {help}"
        );
    }

    #[cfg(feature = "terminal-tui")]
    #[tokio::test]
    async fn slash_model_show_current_emits_system_message() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let session = crate::chat::session::ChatSession::new("kimi-code", "kimi-code");
        let ctx = CommandContext {
            model_name: "kimi-code",
            provider_name: "kimi-code",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };

        let text = command_output(super::dispatch("/model", &ctx).await);

        assert!(text.contains("Current model: kimi-code"));
        // BUG-07: bare `/model` now advertises the live-switch command.
        assert!(text.contains("/model <name>"));
        assert_system_message_added(text, "Current model: kimi-code");
    }

    #[tokio::test]
    async fn slash_model_lists_release_catalog_models() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let session = crate::chat::session::ChatSession::new("openai-codex", "gpt-6.2-sol");
        let ctx = CommandContext {
            model_name: "gpt-6.2-sol",
            provider_name: "openai-codex",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };
        let text = command_output(super::dispatch("/model", &ctx).await);
        let current = crate::i18n::tr_args("chat.cmd.model_current", &[("model", ctx.model_name)]);
        assert_eq!(
            text,
            format!(
                "{current}\nAvailable (openai-codex): gpt-6.2-sol, o4-mini, gpt-6.2-astra, gpt-6-astra, gpt-6.1-sol, gpt-6.1-terra, gpt-6-luna, gpt-5.3-codex, gpt-5.1"
            ),
            "current feedback and release order must be preserved"
        );
    }

    /// Bug #3: the `dispatch` fallback for `/provider <name>` must no longer tell
    /// the user to restart (hot-switch is now wired in the chat run loop). It
    /// reports an in-session switch instead.
    #[cfg(feature = "terminal-tui")]
    #[tokio::test]
    async fn slash_provider_switch_does_not_require_restart() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let session = crate::chat::session::ChatSession::new("kimi-code", "kimi-code");
        let ctx = CommandContext {
            model_name: "kimi-code",
            provider_name: "kimi-code",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };

        let text = command_output(super::dispatch("/provider openrouter", &ctx).await);

        assert!(
            !text.to_lowercase().contains("restart"),
            "provider switch must not ask the user to restart: {text}"
        );
        assert!(
            text.contains("openrouter"),
            "feedback should name the target provider: {text}"
        );
    }

    #[cfg(feature = "terminal-tui")]
    #[tokio::test]
    async fn slash_tools_lists_registered_emits_system_message() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(TestTool)];
        let session = crate::chat::session::ChatSession::new("kimi-code", "kimi-code");
        let ctx = CommandContext {
            model_name: "kimi-code",
            provider_name: "kimi-code",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };

        let text = command_output(super::dispatch("/tools", &ctx).await);

        assert!(text.contains("Ready tool capabilities (1):"));
        assert!(text.contains("test_tool"));
        assert!(text.contains("Test tool description"));
        let detail = command_output(super::dispatch("/tools test_tool", &ctx).await);
        assert!(detail.contains("Ready: executable native backend 'test_tool' is registered"));
        assert_system_message_added(text, "Ready tool capabilities (1):");
    }

    /// BUG-08 round-2: `/export md` must contain the actual conversation bodies,
    /// not just the header. Build a session with real turns (mirroring what the
    /// ReduxDriver `Completed` arm now populates) and assert the exported
    /// Markdown carries every user/assistant message body.
    #[test]
    fn export_md_includes_all_turn_bodies() {
        let mut session = crate::chat::session::ChatSession::new("kimi-code", "kimi2.6");
        session.add_user_turn("EXPORT_USER_MSG_ALPHA");
        session.add_assistant_turn("EXPORT_ASSISTANT_MSG_BETA", Vec::new());
        session.add_user_turn("EXPORT_USER_MSG_GAMMA");
        session.add_assistant_turn("EXPORT_ASSISTANT_MSG_DELTA", Vec::new());

        let body = export_session_body_in_unique_tempdir(&session, "md");

        // Every turn body present (not just the Provider/Model/Date header).
        assert!(body.contains("EXPORT_USER_MSG_ALPHA"), "user turn 1 missing: {body}");
        assert!(body.contains("EXPORT_ASSISTANT_MSG_BETA"), "assistant turn 1 missing");
        assert!(body.contains("EXPORT_USER_MSG_GAMMA"), "user turn 2 missing");
        assert!(body.contains("EXPORT_ASSISTANT_MSG_DELTA"), "assistant turn 2 missing");
        assert!(body.contains("**You**"), "user role label missing");
        assert!(body.contains("**PRX**"), "assistant role label missing");
        // Header present and file is materially larger than the empty-session case.
        assert!(body.contains("kimi2.6"), "model header missing");
        assert!(body.len() > 200, "export looks truncated/empty: {} bytes", body.len());
    }

    /// BUG-08 round-2: JSON export round-trips every turn body.
    #[test]
    fn export_json_includes_all_turn_bodies() {
        let mut session = crate::chat::session::ChatSession::new("kimi-code", "kimi2.6");
        session.add_user_turn("JSON_USER_EPSILON");
        session.add_assistant_turn("JSON_ASSISTANT_ZETA", Vec::new());

        let body = export_session_body_in_unique_tempdir(&session, "json");

        assert!(body.contains("JSON_USER_EPSILON"));
        assert!(body.contains("JSON_ASSISTANT_ZETA"));
        let parsed = crate::chat::session::ChatSession::from_json(&body).expect("test: json must re-parse");
        assert_eq!(parsed.turn_count(), 2);
    }

    #[test]
    fn export_json_includes_usage_metadata_without_breaking_session_import() {
        let mut session = crate::chat::session::ChatSession::new("openai", "gpt-4o-mini");
        session.add_user_turn("usage json");
        session.add_assistant_turn("metered response", Vec::new());
        session
            .token_usage_records
            .push(crate::chat::session::MainSessionTokenUsageRecord {
                root_agent: None,
                settlement_id: None,
                provider: "openai".to_string(),
                model: "gpt-4o-mini".to_string(),
                prompt_tokens: 1_000,
                completion_tokens: 500,
                total_tokens: 1_500,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                source: crate::llm::route_decision::TokenUsageSource::Reported,
                cost_usd: Some(0.0105),
                settlement_class: None,
            });

        let body = export_session_body_in_unique_tempdir(&session, "json");

        let parsed = crate::chat::session::ChatSession::from_json(&body).expect("extra usage field must be ignored");
        assert_eq!(parsed.turn_count(), 2);

        let value: serde_json::Value = serde_json::from_str(&body).expect("json export should parse");
        assert_eq!(
            value
                .pointer("/usage/totals/total_tokens")
                .and_then(serde_json::Value::as_u64),
            Some(1_500)
        );
        assert_eq!(
            value
                .pointer("/usage/totals/real_tokens")
                .and_then(serde_json::Value::as_u64),
            Some(1_500)
        );
        assert_eq!(
            value
                .pointer("/usage/totals/estimated_tokens")
                .and_then(serde_json::Value::as_u64),
            Some(0)
        );
        assert_eq!(
            value
                .pointer("/usage/turns/0/turn_index")
                .and_then(serde_json::Value::as_u64),
            Some(1)
        );
        assert_eq!(
            value
                .pointer("/usage/turns/0/source")
                .and_then(serde_json::Value::as_str),
            Some("reported")
        );
        assert_eq!(
            value
                .pointer("/usage/records/0/provider")
                .and_then(serde_json::Value::as_str),
            Some("openai")
        );
    }

    #[test]
    fn export_md_includes_compact_usage_totals_line() {
        let mut session = crate::chat::session::ChatSession::new("ollama", "llama3");
        session.add_user_turn("usage md");
        session.add_assistant_turn("metered response", Vec::new());
        session
            .token_usage_records
            .push(crate::chat::session::MainSessionTokenUsageRecord {
                root_agent: None,
                settlement_id: None,
                provider: "ollama".to_string(),
                model: "llama3".to_string(),
                prompt_tokens: 1_000,
                completion_tokens: 500,
                total_tokens: 1_500,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                source: crate::llm::route_decision::TokenUsageSource::Estimated,
                cost_usd: None,
                settlement_class: None,
            });

        let body = export_session_body_in_unique_tempdir(&session, "md");

        assert!(
            body.contains("**Usage**: ~1.5k tok (real 0, est ~1.5k) | **Cost**: cost unknown"),
            "usage line missing: {body}"
        );
    }

    /// Phase 3: `/cost` reports metered prompt/completion/total tokens and cost,
    /// not transcript chars/4.
    #[cfg(feature = "terminal-tui")]
    #[tokio::test]
    async fn slash_cost_reports_metered_tokens_and_cost() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let mut session = crate::chat::session::ChatSession::new("kimi-code", "kimi2.6");
        session.add_user_turn("a fairly long user question that should produce a measurable char count");
        session.add_assistant_turn(
            "an equally substantial assistant reply with plenty of characters",
            Vec::new(),
        );
        session
            .token_usage_records
            .push(crate::chat::session::MainSessionTokenUsageRecord {
                root_agent: None,
                settlement_id: None,
                provider: "openai".to_string(),
                model: "gpt-4o-mini".to_string(),
                prompt_tokens: 1_000,
                completion_tokens: 500,
                total_tokens: 1_500,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                source: crate::llm::route_decision::TokenUsageSource::Reported,
                cost_usd: Some(0.0105),
                settlement_class: None,
            });
        let ctx = CommandContext {
            model_name: "kimi2.6",
            provider_name: "kimi-code",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };

        let text = command_output(super::dispatch("/cost", &ctx).await);

        assert!(text.contains("Turns:        2"), "cost should report 2 turns: {text}");
        assert!(
            text.contains("Prompt tokens:     1.0k (incl. cache)"),
            "prompt tokens missing: {text}"
        );
        assert!(
            text.contains("Completion tokens: 500"),
            "completion tokens missing: {text}"
        );
        assert!(text.contains("Total tokens:      1.5k"), "total tokens missing: {text}");
        assert!(
            text.contains("Source split:      real 1.5k, est ~0"),
            "source split missing: {text}"
        );
        assert!(
            text.contains("Cost:              $0.0105"),
            "display cost missing: {text}"
        );
        assert!(
            !text.contains("Total chars"),
            "chars/4 estimate must not be reported: {text}"
        );
    }

    #[cfg(feature = "terminal-tui")]
    #[tokio::test]
    async fn slash_cost_reports_cache_token_breakdown_when_present() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let mut session = crate::chat::session::ChatSession::new("anthropic", "claude-sonnet-4-20250514");
        session
            .token_usage_records
            .push(crate::chat::session::MainSessionTokenUsageRecord {
                root_agent: None,
                settlement_id: None,
                provider: "anthropic".to_string(),
                model: "claude-sonnet-4-20250514".to_string(),
                prompt_tokens: 1_500,
                completion_tokens: 200,
                total_tokens: 1_700,
                cache_creation_input_tokens: 300,
                cache_read_input_tokens: 700,
                source: crate::llm::route_decision::TokenUsageSource::Reported,
                cost_usd: Some(0.005_835),
                settlement_class: None,
            });
        let ctx = CommandContext {
            model_name: "claude-sonnet-4-20250514",
            provider_name: "anthropic",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };

        let text = command_output(super::dispatch("/cost", &ctx).await);

        assert!(
            text.contains("Prompt tokens:     1.5k (incl. cache)"),
            "prompt total should include cache tokens: {text}"
        );
        assert!(text.contains("Cache write tokens: 300"), "cache write missing: {text}");
        assert!(text.contains("Cache read tokens:  700"), "cache read missing: {text}");
    }

    /// Phase 3: estimated records are visibly marked with `~`.
    #[cfg(feature = "terminal-tui")]
    #[tokio::test]
    async fn slash_cost_marks_estimated_usage() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let mut session = crate::chat::session::ChatSession::new("kimi-code", "kimi2.6");
        session
            .token_usage_records
            .push(crate::chat::session::MainSessionTokenUsageRecord {
                root_agent: None,
                settlement_id: None,
                provider: "other".to_string(),
                model: "estimated-model".to_string(),
                prompt_tokens: 0,
                completion_tokens: 250,
                total_tokens: 250,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                source: crate::llm::route_decision::TokenUsageSource::Estimated,
                cost_usd: Some(0.0001),
                settlement_class: None,
            });
        let ctx = CommandContext {
            model_name: "kimi2.6",
            provider_name: "kimi-code",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };

        let text = command_output(super::dispatch("/cost", &ctx).await);

        assert!(
            text.contains("Total tokens:      ~250"),
            "estimated total should be marked: {text}"
        );
        assert!(
            text.contains("Source split:      real 0, est ~250"),
            "estimated split missing: {text}"
        );
    }

    /// Phase 3: no-price models surface unknown cost instead of `$0`.
    #[cfg(feature = "terminal-tui")]
    #[tokio::test]
    async fn slash_cost_reports_unknown_for_unpriced_usage() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let mut session = crate::chat::session::ChatSession::new("ollama", "llama3");
        session
            .token_usage_records
            .push(crate::chat::session::MainSessionTokenUsageRecord {
                root_agent: None,
                settlement_id: None,
                provider: "ollama".to_string(),
                model: "llama3".to_string(),
                prompt_tokens: 100,
                completion_tokens: 50,
                total_tokens: 150,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                source: crate::llm::route_decision::TokenUsageSource::Reported,
                cost_usd: None,
                settlement_class: None,
            });
        let ctx = CommandContext {
            model_name: "llama3",
            provider_name: "ollama",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };

        let text = command_output(super::dispatch("/cost", &ctx).await);

        assert!(
            text.contains("Cost:              cost unknown"),
            "unknown cost missing: {text}"
        );
        assert!(
            !text.contains("Cost:              $0"),
            "unknown cost must not be rendered as zero: {text}"
        );
    }

    /// BUG-06 round-2: empty session still reports zero.
    #[cfg(feature = "terminal-tui")]
    #[tokio::test]
    async fn slash_cost_reports_zero_for_empty_session() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let session = crate::chat::session::ChatSession::new("kimi-code", "kimi2.6");
        let ctx = CommandContext {
            model_name: "kimi2.6",
            provider_name: "kimi-code",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };

        let text = command_output(super::dispatch("/cost", &ctx).await);

        assert!(
            text.contains("Turns:        0"),
            "empty session cost must be 0 turns: {text}"
        );
        assert!(
            text.contains("Total tokens:      0"),
            "empty session should report 0 tokens: {text}"
        );
        assert!(
            text.contains("Cost:              $0.0000"),
            "empty session should report zero known cost: {text}"
        );
    }

    #[tokio::test]
    async fn slash_msg_stays_unregistered_in_command_dispatch() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let session = crate::chat::session::ChatSession::new("mock", "prx-model");
        let ctx = CommandContext {
            model_name: "prx-model",
            provider_name: "mock",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };
        assert!(matches!(
            super::dispatch("/msg local prx-session hello", &ctx).await,
            CommandResult::HandledWithOutput(text)
                if text == "Unknown command: /msg local prx-session hello. Type /help for available commands."
        ));
    }

    #[tokio::test]
    async fn slash_resume_parses_list_last_and_id() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let session = crate::chat::session::ChatSession::new("kimi-code", "kimi2.6");
        let ctx = CommandContext {
            model_name: "kimi2.6",
            provider_name: "kimi-code",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };

        assert!(matches!(
            super::dispatch("/resume", &ctx).await,
            CommandResult::ResumeAction(ResumeCommand::List)
        ));
        assert!(matches!(
            super::dispatch("/resume last", &ctx).await,
            CommandResult::ResumeAction(ResumeCommand::Last)
        ));
        assert!(matches!(
            super::dispatch("/resume abc-123", &ctx).await,
            CommandResult::ResumeAction(ResumeCommand::Id(id)) if id == "abc-123"
        ));
    }

    #[tokio::test]
    async fn slash_branch_and_rewind_parse_history_actions() {
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let session = crate::chat::session::ChatSession::new("kimi-code", "kimi2.6");
        let ctx = CommandContext {
            model_name: "kimi2.6",
            provider_name: "kimi-code",
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };

        assert!(matches!(
            super::dispatch("/branch", &ctx).await,
            CommandResult::HistoryAction(super::HistoryCommand::BranchList)
        ));
        assert!(matches!(
            super::dispatch("/branch 2", &ctx).await,
            CommandResult::HistoryAction(super::HistoryCommand::Branch(n)) if n == "2"
        ));
        assert!(matches!(
            super::dispatch("/rewind 1", &ctx).await,
            CommandResult::HistoryAction(super::HistoryCommand::Rewind(n)) if n == "1"
        ));
        assert!(matches!(
            super::dispatch("/rewind", &ctx).await,
            CommandResult::HistoryAction(super::HistoryCommand::Rewind(n)) if n.is_empty()
        ));
    }

    #[test]
    fn export_redacts_session_content_without_losing_unicode_or_tool_shape() {
        let secret = "AKIAABCDEFGHIJKLMNOP";
        let mut session = crate::chat::session::ChatSession::new("provider", "model");
        session.title = format!("\u{42d}\u{43a}\u{441}\u{43f}\u{43e}\u{440}\u{442} {secret} ✅");
        session.add_assistant_turn(
            &format!("Unicode preserved: \u{41f}\u{440}\u{438}\u{432}\u{435}\u{442} 🌍; secret={secret}"),
            vec![crate::chat::session::ToolCallSummary {
                name: "shell".to_string(),
                args_preview: format!(r#"{{"password":"tiny","cmd":"echo {secret} مرحبا","count":2}}"#),
                success: true,
                task_id: Some(3),
                sequence: Some(4),
            }],
        );

        let json = export_session_body_in_unique_tempdir(&session, "json");
        let markdown = export_session_body_in_unique_tempdir(&session, "md");
        assert!(!json.contains(secret));
        assert!(!markdown.contains(secret));
        assert!(json.contains("\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442}"));
        let decoded: crate::chat::session::ChatSession = serde_json::from_str(&json).unwrap();
        let tool_call = decoded
            .turns
            .first()
            .and_then(|turn| turn.tool_calls.first())
            .expect("tool summary shape must round-trip");
        assert_eq!(tool_call.task_id, Some(3));
        assert_eq!(tool_call.sequence, Some(4));
        assert!(tool_call.args_preview.contains("[REDACTED]"));
        let args: serde_json::Value = serde_json::from_str(&tool_call.args_preview).unwrap();
        assert_eq!(
            args.get("password").and_then(serde_json::Value::as_str),
            Some("[REDACTED]")
        );
        assert_eq!(args.get("count").and_then(serde_json::Value::as_i64), Some(2));
    }

    /// USERINFO-2: `/provider` and `/export` name the provider; a `custom:`
    /// URL may carry `user:password@`.
    #[tokio::test]
    async fn provider_feedback_and_export_name_the_provider_without_url_userinfo() {
        const LABEL: &str = "custom:http://u:SECRET-fixture-pw@127.0.0.1:1/v1";
        let memory = NoneMemory::new();
        let tools: Vec<Box<dyn Tool>> = Vec::new();
        let session = crate::chat::session::ChatSession::new(LABEL, "fixture-model");
        let ctx = CommandContext {
            model_name: "fixture-model",
            provider_name: LABEL,
            chat_session: &session,
            tools_registry: &tools,
            mem: &memory,
        };
        let mut rendered = vec![
            command_output(super::dispatch("/provider", &ctx).await),
            command_output(super::dispatch(&format!("/provider {LABEL}"), &ctx).await),
        ];
        rendered.push(export_session_body_in_unique_tempdir(&session, "md"));
        rendered.push(export_session_body_in_unique_tempdir(&session, "json"));
        for text in rendered {
            assert!(text.contains("[redacted]@127.0.0.1:1"), "{text}");
            assert!(!text.contains("SECRET-fixture-pw"), "{text}");
        }
    }
}
