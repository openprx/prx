//! Claude-CLI-style real-time categorized turn activity status.
//!
//! Classifies active tool calls into semantic categories mirroring
//! `console/src/lib/chatTrace.ts::classifyTool` and resolves the highest-priority
//! live status for an active turn so the TUI never labels every state "Thinking".

use super::layout::BottomChromeView;
use super::{ConversationLine, ToolStatus};
use crate::chat::sessions::model::ManagedKind;

/// Maximum characters kept for a compact tool target inside a live activity label.
const LIVE_TARGET_MAX_CHARS: usize = 36;

/// Semantic tool category mirroring `console/src/lib/chatTrace.ts::ToolCategory`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolCategory {
    Read,
    Search,
    Edit,
    Shell,
    Web,
    Agent,
    Memory,
    Mcp,
    Other,
}

impl ToolCategory {
    /// Short lowercase badge used in settled Turn Process summaries
    /// (e.g. `3 tools (read ×2, shell)`).
    #[must_use]
    pub const fn summary_label(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Search => "search",
            Self::Edit => "edit",
            Self::Shell => "shell",
            Self::Web => "web",
            Self::Agent => "agent",
            Self::Memory => "memory",
            Self::Mcp => "mcp",
            Self::Other => "tool",
        }
    }

    /// Capitalized present-participle verb for single / primary category labels.
    #[must_use]
    pub const fn gerund_capitalized(self) -> &'static str {
        match self {
            Self::Read => "Reading",
            Self::Search => "Searching",
            Self::Edit => "Editing",
            Self::Shell => "Running",
            Self::Web => "Fetching",
            Self::Agent => "Delegating",
            Self::Memory => "Querying memory",
            Self::Mcp => "Calling MCP",
            Self::Other => "Working",
        }
    }

    /// Lowercase present-participle verb used as the second verb in mixed parallel labels
    /// (e.g. `Reading & searching (4 tools)`).
    #[must_use]
    pub const fn gerund_lower(self) -> &'static str {
        match self {
            Self::Read => "reading",
            Self::Search => "searching",
            Self::Edit => "editing",
            Self::Shell => "running",
            Self::Web => "fetching",
            Self::Agent => "delegating",
            Self::Memory => "querying memory",
            Self::Mcp => "calling MCP",
            Self::Other => "working",
        }
    }

    /// Homogeneous parallel-tool label when `count >= 2` tools of the same category run.
    #[must_use]
    pub fn parallel_same_category_label(self, count: usize) -> String {
        match self {
            Self::Read => format!("Reading {count} files"),
            Self::Search => format!("Searching {count} targets"),
            Self::Edit => format!("Editing {count} files"),
            Self::Shell => format!("Running {count} commands"),
            Self::Web => format!("Fetching {count} pages"),
            Self::Agent => format!("Delegating {count} agents"),
            Self::Memory => format!("Querying memory ({count} calls)"),
            Self::Mcp => format!("Calling {count} MCP tools"),
            Self::Other => format!("Working ({count} tools)"),
        }
    }

    const fn target_fields(self) -> &'static [&'static str] {
        match self {
            Self::Shell => &["command", "cmd", "script", "args", "cwd"],
            Self::Read => &[
                "path",
                "file_path",
                "filepath",
                "target_file",
                "directory",
                "dir",
                "pattern",
            ],
            Self::Edit => &["path", "file_path", "filepath", "target_file", "file"],
            Self::Search => &["pattern", "query", "regex", "text", "path", "glob"],
            Self::Web => &["url", "uri", "query", "q", "search_query"],
            Self::Agent => &["agent", "role", "task", "prompt", "message", "session_id", "goal"],
            Self::Memory => &["query", "key", "topic", "category", "content", "id"],
            Self::Mcp => &["query", "path", "url", "command", "name", "id", "title", "message"],
            Self::Other => &[
                "command",
                "path",
                "file_path",
                "query",
                "pattern",
                "url",
                "task",
                "prompt",
                "message",
                "name",
                "title",
            ],
        }
    }
}

/// Classify a tool name into a [`ToolCategory`], mirroring
/// `console/src/lib/chatTrace.ts::classifyTool`.
#[must_use]
pub fn classify_tool(name: &str) -> ToolCategory {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return ToolCategory::Other;
    }
    if lower.starts_with("mcp__") || lower.starts_with("mcp:") || lower.starts_with("mcp.") {
        return ToolCategory::Mcp;
    }
    if lower == "shell"
        || lower == "bash"
        || lower == "exec"
        || lower == "terminal"
        || lower.contains("command")
        || lower.contains("shell")
        || lower.contains("process")
    {
        return ToolCategory::Shell;
    }
    if lower.contains("edit")
        || lower.contains("write")
        || lower.contains("patch")
        || lower.contains("delete_file")
        || lower.contains("create_file")
        || lower.contains("move_file")
    {
        return ToolCategory::Edit;
    }
    if lower.contains("read")
        || lower == "ls"
        || lower == "glob"
        || lower == "list_dir"
        || lower == "file_list"
        || lower == "tree"
        || lower.contains("view_file")
    {
        return ToolCategory::Read;
    }
    if lower.contains("grep")
        || lower.contains("ripgrep")
        || lower.contains("find")
        || (lower.contains("search") && !lower.contains("web") && !lower.contains("memory"))
    {
        return ToolCategory::Search;
    }
    if lower.contains("web")
        || lower.contains("fetch")
        || lower.contains("http")
        || lower.contains("browser")
        || lower.contains("url")
    {
        return ToolCategory::Web;
    }
    if lower.contains("memory") || lower.contains("recall") || lower.contains("knowledge") || lower.contains("kb_") {
        return ToolCategory::Memory;
    }
    if lower.contains("agent")
        || lower.contains("session")
        || lower.contains("spawn")
        || lower.contains("delegate")
        || lower.contains("subagent")
    {
        return ToolCategory::Agent;
    }
    ToolCategory::Other
}

/// Extract a compact single-line target from raw JSON tool arguments.
#[must_use]
pub fn extract_tool_target(tool_name: &str, args_full: &str, ascii: bool) -> Option<String> {
    let category = classify_tool(tool_name);
    let parsed = serde_json::from_str::<serde_json::Value>(args_full).ok()?;
    let map = parsed.as_object()?;
    let raw = category.target_fields().iter().find_map(|field| {
        map.get(*field)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    })?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let formatted = match category {
        ToolCategory::Web => compact_url_target(&collapsed),
        ToolCategory::Read | ToolCategory::Edit => compact_path_target(&collapsed, LIVE_TARGET_MAX_CHARS, ascii),
        _ => clamp_target(&collapsed, LIVE_TARGET_MAX_CHARS, ascii),
    };
    Some(formatted)
}

fn compact_url_target(raw: &str) -> String {
    let stripped = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw)
        .trim_end_matches('/');
    clamp_target(stripped, LIVE_TARGET_MAX_CHARS, false)
}

fn compact_path_target(path: &str, max_chars: usize, ascii: bool) -> String {
    if path.chars().count() <= max_chars {
        return path.to_owned();
    }
    let ellipsis = if ascii { "..." } else { "\u{2026}" };
    let keep = max_chars.saturating_sub(ellipsis.chars().count()).max(1);
    let total = path.chars().count();
    let tail: String = path.chars().skip(total.saturating_sub(keep)).collect();
    format!("{ellipsis}{tail}")
}

fn clamp_target(text: &str, max_chars: usize, ascii: bool) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let ellipsis = if ascii { "..." } else { "\u{2026}" };
    let keep = max_chars.saturating_sub(ellipsis.chars().count()).max(1);
    let prefix: String = text.chars().take(keep).collect();
    format!("{prefix}{ellipsis}")
}

/// Format the live status label for a single running tool call.
#[must_use]
pub fn single_tool_label(tool_name: &str, args_full: &str, ascii: bool) -> String {
    let category = classify_tool(tool_name);
    let target = extract_tool_target(tool_name, args_full, ascii);
    match category {
        ToolCategory::Read => target.map_or_else(|| "Reading files".to_owned(), |t| format!("Reading {t}")),
        ToolCategory::Search => target.map_or_else(|| "Searching".to_owned(), |t| format!("Searching {t}")),
        ToolCategory::Edit => target.map_or_else(|| "Editing files".to_owned(), |t| format!("Editing {t}")),
        ToolCategory::Shell => target.map_or_else(|| "Running command".to_owned(), |t| format!("Running {t}")),
        ToolCategory::Web => target.map_or_else(|| "Fetching web".to_owned(), |t| format!("Fetching {t}")),
        ToolCategory::Agent => target.map_or_else(|| "Delegating".to_owned(), |t| format!("Delegating {t}")),
        ToolCategory::Memory => "Querying memory".to_owned(),
        ToolCategory::Mcp => format!("Calling MCP {tool_name}"),
        ToolCategory::Other => format!("Working ({tool_name})"),
    }
}

/// Format the live status label for one or more concurrently running tool calls.
#[must_use]
pub fn running_tools_label(running: &[(&str, &str)], ascii: bool) -> String {
    match running {
        [] => "Working".to_owned(),
        [(name, args)] => single_tool_label(name, args, ascii),
        many => {
            let mut counts: Vec<(ToolCategory, usize)> = Vec::new();
            for (name, _) in many {
                let category = classify_tool(name);
                if let Some((_, count)) = counts.iter_mut().find(|(cat, _)| *cat == category) {
                    *count = count.saturating_add(1);
                } else {
                    counts.push((category, 1));
                }
            }
            if let [(only_category, count)] = counts.as_slice() {
                return only_category.parallel_same_category_label(*count);
            }
            // Stable descending sort by tool count (ties keep first-seen order).
            counts.sort_by_key(|a| std::cmp::Reverse(a.1));
            match (counts.first(), counts.get(1)) {
                (Some((first, _)), Some((second, _))) => {
                    format!(
                        "{} & {} ({} tools)",
                        first.gerund_capitalized(),
                        second.gerund_lower(),
                        many.len()
                    )
                }
                _ => format!("Working ({} tools)", many.len()),
            }
        }
    }
}

/// What the active main turn is currently doing, resolved by strict priority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnActivity {
    /// A provider retry / rate-limit wait with an active countdown.
    ProviderWait {
        attempt: u32,
        label: &'static str,
        seconds_left: u64,
    },
    /// One or more tools executing concurrently.
    RunningTools { label: String, count: usize },
    /// Waiting on one or more running background agents.
    WaitingForAgents(usize),
    /// Actively streaming model reasoning tokens.
    Thinking,
    /// Actively streaming assistant answer text.
    Responding,
    /// Waiting for first token (no reasoning, no text, no tools).
    Working,
}

impl TurnActivity {
    /// Human-readable categorized status phrase.
    #[must_use]
    pub fn label(&self, ascii: bool) -> String {
        match self {
            Self::ProviderWait {
                attempt,
                label,
                seconds_left,
            } => {
                let remaining = crate::chat::sessions::model::format_elapsed_compact(*seconds_left);
                let sep = if ascii { " | " } else { " \u{00B7} " };
                if *attempt > 0 {
                    format!("Retrying #{attempt} ({label}{sep}{remaining})")
                } else {
                    format!("Retrying ({label}{sep}{remaining})")
                }
            }
            Self::RunningTools { label, .. } => label.clone(),
            Self::WaitingForAgents(1) => crate::i18n::tr("chat.activity.waiting_agents_one"),
            Self::WaitingForAgents(count) => {
                let count_str = count.to_string();
                crate::i18n::tr_args("chat.activity.waiting_agents_other", &[("count", &count_str)])
            }
            Self::Thinking => crate::i18n::tr("chat.activity.thinking"),
            Self::Responding => "Responding".to_owned(),
            Self::Working => "Working".to_owned(),
        }
    }
}

/// Whether a running tool call is explicitly joining child agent sessions.
fn is_sessions_spawn_join(tool_name: &str, args_full: &str) -> bool {
    tool_name == "sessions_spawn"
        && serde_json::from_str::<serde_json::Value>(args_full)
            .ok()
            .and_then(|args| {
                args.get("action")
                    .and_then(serde_json::Value::as_str)
                    .map(|action| action == "join")
            })
            .unwrap_or(false)
}

/// Resolve the active turn's [`TurnActivity`] at `now`.
///
/// Priority:
/// 1. `ProviderWait` countdown
/// 2. Running tool calls (classified single / homogeneous parallel / mixed parallel)
/// 3. Waiting for background agents
/// 4. Active reasoning (`draft.reasoning_active && draft.reasoning_chars > 0`)
/// 5. Streaming answer text (`!draft.accumulated.is_empty()`)
/// 6. Default waiting-for-first-token (`Working`)
#[must_use]
pub fn classify_turn_activity<V: BottomChromeView + ?Sized>(
    state: &V,
    now: chrono::DateTime<chrono::Utc>,
) -> TurnActivity {
    if let Some(wait) = state.provider_wait()
        && let Some(seconds_left) = wait.seconds_left(now)
    {
        return TurnActivity::ProviderWait {
            attempt: wait.attempt,
            label: wait.label,
            seconds_left,
        };
    }

    let running: Vec<(&str, &str)> = state
        .conversation_lines()
        .iter()
        .filter_map(|line| match line {
            ConversationLine::ToolResult {
                tool_name,
                args_full,
                status: ToolStatus::Running,
                ..
            } => Some((tool_name.as_str(), args_full.as_str())),
            _ => None,
        })
        .collect();

    let running_agents = state
        .sessions_entries()
        .iter()
        .filter(|entry| entry.kind == ManagedKind::Agent.as_str() && !entry.is_terminal())
        .count();

    if !running.is_empty() {
        if running.iter().all(|(name, args)| is_sessions_spawn_join(name, args)) {
            return TurnActivity::WaitingForAgents(running_agents.max(running.len()));
        }
        return TurnActivity::RunningTools {
            label: running_tools_label(&running, state.ascii_fallback()),
            count: running.len(),
        };
    }

    if running_agents > 0 {
        return TurnActivity::WaitingForAgents(running_agents);
    }

    if let Some(draft) = state.streaming() {
        if draft.reasoning_active && draft.reasoning_chars > 0 {
            return TurnActivity::Thinking;
        }
        if !draft.accumulated.is_empty() {
            return TurnActivity::Responding;
        }
    }

    TurnActivity::Working
}

/// Resolve the active turn's [`TurnActivity`] using the current wall clock.
#[must_use]
pub(super) fn turn_activity<V: BottomChromeView + ?Sized>(state: &V) -> TurnActivity {
    classify_turn_activity(state, chrono::Utc::now())
}
