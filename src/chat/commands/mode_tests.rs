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

fn extract_routed_slash_commands(source: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for raw_line in source.lines() {
        // Strip single-line comments before scanning.
        let line = raw_line.split("//").next().unwrap_or("");
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Only inspect lines that actually route or match slash commands/prefixes.
        let is_routing_line = trimmed.contains("== \"/")
            || trimmed.contains("starts_with(\"/")
            || trimmed.contains("strip_prefix(\"/")
            || trimmed.contains("matches!(")
            || trimmed.contains("for prefix in [")
            || trimmed.starts_with("\"/")
            || trimmed.contains("| \"/");
        if !is_routing_line {
            continue;
        }
        let mut rest = trimmed;
        while let Some(pos) = rest.find("\"/") {
            let after_quote = &rest[pos + 1..];
            let Some(end_quote) = after_quote.find('"') else {
                break;
            };
            let literal = &after_quote[..end_quote];
            let token = literal.split_whitespace().next().unwrap_or("");
            if token.len() > 1 && token.starts_with('/') && token[1..].bytes().all(|b| b.is_ascii_lowercase()) {
                found.insert(token.to_string());
            }
            rest = &after_quote[end_quote + 1..];
        }
    }
    found
}

#[test]
fn command_registry_covers_all_known_parser_commands() {
    let mut commands = BTreeSet::new();
    for spec in super::command_specs() {
        assert!(
            spec.name.starts_with('/'),
            "command name must start with '/': {}",
            spec.name
        );
        assert!(commands.insert(spec.name), "duplicate command spec: {}", spec.name);
        assert!(
            spec.description_key().is_some(),
            "every command spec must map to an i18n description key: {}",
            spec.name
        );
        for alias in spec.aliases {
            assert!(alias.starts_with('/'), "alias must start with '/': {alias}");
            assert!(commands.insert(*alias), "duplicate command alias: {alias}");
        }
    }

    // Complete explicit list of all routed commands & aliases (including queue, mouse, level, msg, mcp).
    for cmd in [
        "/msg",
        "/help",
        "/quit",
        "/exit",
        "/plan",
        "/edit",
        "/auto",
        "/tools",
        "/mcp",
        "/status",
        "/cost",
        "/workers",
        "/queue",
        "/model",
        "/level",
        "/provider",
        "/resume",
        "/branch",
        "/rewind",
        "/apply",
        "/memory",
        "/export",
        "/copy",
        "/mouse",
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

    // Track priority input prefixes explicitly and verify no overlap with standalone slash commands.
    let prefixes: BTreeSet<&str> = super::INPUT_PREFIX_SPECS.iter().copied().collect();
    assert!(prefixes.contains("/now"), "INPUT_PREFIX_SPECS must track /now");
    assert!(
        prefixes.contains("/priority"),
        "INPUT_PREFIX_SPECS must track /priority"
    );
    assert!(prefixes.contains("!!"), "INPUT_PREFIX_SPECS must track !!");
    for prefix in &prefixes {
        assert!(
            !commands.contains(prefix),
            "input prefix {prefix} must not duplicate a standalone command spec"
        );
    }

    // Automated drift guard: every slash command routed across chat parsers/run loops
    // must exist in COMMAND_SPECS (name or alias) or INPUT_PREFIX_SPECS.
    let sources: &[(&str, &str)] = &[
        ("src/chat/run/commands.rs", include_str!("../run/commands.rs")),
        ("src/chat/active_turn.rs", include_str!("../active_turn.rs")),
        ("src/chat/sessions/command.rs", include_str!("../sessions/command.rs")),
        ("src/chat/commands/msg.rs", include_str!("msg.rs")),
        ("src/chat/commands/status.rs", include_str!("status.rs")),
        ("src/chat/input_queue.rs", include_str!("../input_queue.rs")),
        ("src/chat/commands.rs", include_str!("../commands.rs")),
    ];
    for (file, source) in sources {
        for routed in extract_routed_slash_commands(source) {
            assert!(
                commands.contains(routed.as_str()) || prefixes.contains(routed.as_str()),
                "drift detected: routed command `{routed}` in {file} is missing from COMMAND_SPECS / INPUT_PREFIX_SPECS"
            );
        }
    }
}

#[test]
fn help_text_is_generated_from_command_registry() {
    use crate::i18n::LocaleId;

    let help = super::help_text_for_locale(LocaleId::En);
    let help_zh = super::help_text_for_locale(LocaleId::ZhCn);
    for spec in super::command_specs() {
        assert!(help.contains(spec.name), "/help (en) must list {}: {help}", spec.name);
        assert!(
            help_zh.contains(spec.name),
            "/help (zh-CN) must list {}: {help_zh}",
            spec.name
        );
        assert!(
            help.contains(&spec.localized_description_in(LocaleId::En)),
            "/help (en) must include description for {}: {help}",
            spec.name
        );
        assert!(
            help_zh.contains(&spec.localized_description_in(LocaleId::ZhCn)),
            "/help (zh-CN) must include localized description for {}: {help_zh}",
            spec.name
        );
        for alias in spec.aliases {
            assert!(help.contains(alias), "/help must list alias {alias}: {help}");
            assert!(
                help_zh.contains(alias),
                "/help (zh-CN) must list alias {alias}: {help_zh}"
            );
        }
    }
    for prefix in super::INPUT_PREFIX_SPECS {
        assert!(
            help.contains(prefix),
            "/help (en) must document input prefix {prefix}: {help}"
        );
        assert!(
            help_zh.contains(prefix),
            "/help (zh-CN) must document input prefix {prefix}: {help_zh}"
        );
    }
    assert!(
        help.contains("Input prefixes"),
        "/help (en) must have Input prefixes section: {help}"
    );
    let zh_prefixes = crate::i18n::catalog::lookup(LocaleId::ZhCn, "chat.cmd.help_input_prefixes");
    assert!(
        help_zh.contains(&zh_prefixes),
        "/help (zh-CN) must have localized Input prefixes section: {help_zh}"
    );
    assert!(help.contains("/theme"), "drift regression: /theme must be in help");
    assert!(help.contains("/mcp"), "drift regression: /mcp must be in help");
    assert!(help.contains("/status"), "drift regression: /status must be in help");
    assert!(help.contains("/queue"), "drift regression: /queue must be in help");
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
            "{current}\nAvailable (openai-codex): gpt-6.2-sol, o4-mini, gpt-6.2-astra, gpt-6-astra, gpt-6.1-sol, gpt-6.1-terra, gpt-6-luna"
        ),
        "current feedback must list active release models only and exclude deprecated/retired entries"
    );
    assert!(
        !text.contains("gpt-5.3-codex"),
        "deprecated model must be excluded: {text}"
    );
    assert!(!text.contains("gpt-5.1"), "deprecated model must be excluded: {text}");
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

/// TUI-05: bare `/memory` and whitespace-only `/memory   ` must return the usage
/// hint (never `Unknown command`), while `/memory <query>` queries memory.
#[tokio::test]
async fn slash_memory_handles_bare_blank_and_query_consistently() {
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

    let usage = crate::i18n::tr("chat.cmd.memory_usage");
    assert_eq!(command_output(super::dispatch("/memory", &ctx).await), usage);
    assert_eq!(command_output(super::dispatch("/memory   ", &ctx).await), usage);

    let empty = command_output(super::dispatch("/memory rust", &ctx).await);
    assert_eq!(
        empty,
        crate::i18n::tr_args("chat.cmd.memory_empty", &[("query", "rust")])
    );
}

/// TUI-01: `/mcp` dispatch reports read-only status without starting external servers.
#[tokio::test]
async fn slash_mcp_dispatch_handles_empty_unavailable_and_usage() {
    let memory = NoneMemory::new();
    let session = crate::chat::session::ChatSession::new("mock", "prx-model");

    // Without an MCP tool attached, diagnostics are unavailable (not "no servers configured").
    let empty_tools: Vec<Box<dyn Tool>> = Vec::new();
    let ctx_unavail = CommandContext {
        model_name: "prx-model",
        provider_name: "mock",
        chat_session: &session,
        tools_registry: &empty_tools,
        mem: &memory,
    };
    let unavail = command_output(super::dispatch("/mcp", &ctx_unavail).await);
    assert!(unavail.contains("MCP diagnostics unavailable:"), "{unavail}");
    assert!(!unavail.contains("Unknown command"), "{unavail}");

    // Extra argument returns usage hint cleanly.
    let usage = command_output(super::dispatch("/mcp extra", &ctx_unavail).await);
    assert_eq!(usage, crate::i18n::tr("chat.cmd.mcp_usage"));

    // With a zero-server McpTool registered, returns explicit empty state without spawning anything.
    let tmp = tempfile::tempdir().expect("tempdir");
    let mcp = crate::tools::McpTool::new(
        std::sync::Arc::new(crate::security::SecurityPolicy::default()),
        crate::config::McpConfig::default(),
        tmp.path().to_path_buf(),
    );
    let tools_with_mcp: Vec<Box<dyn Tool>> = vec![Box::new(mcp)];
    let ctx_empty = CommandContext {
        model_name: "prx-model",
        provider_name: "mock",
        chat_session: &session,
        tools_registry: &tools_with_mcp,
        mem: &memory,
    };
    assert_eq!(
        command_output(super::dispatch("/mcp", &ctx_empty).await),
        "No MCP servers configured."
    );
}

#[tokio::test]
async fn slash_status_dispatches_unified_report_and_rejects_extra_args() {
    let memory = NoneMemory::new();
    let tools: Vec<Box<dyn Tool>> = Vec::new();
    let mut session = crate::chat::session::ChatSession::new("openrouter", "claude-sonnet");
    session.id = "dispatch-status-sess".to_string();
    let ctx = CommandContext {
        model_name: "claude-sonnet",
        provider_name: "openrouter",
        chat_session: &session,
        tools_registry: &tools,
        mem: &memory,
    };

    let status_out = command_output(super::dispatch("/status", &ctx).await);
    assert!(status_out.contains("dispatch-status-sess"), "{status_out}");
    assert!(status_out.contains("openrouter / claude-sonnet"), "{status_out}");
    assert!(!status_out.contains("Unknown command"), "{status_out}");

    let usage = command_output(super::dispatch("/status foo", &ctx).await);
    assert_eq!(usage, crate::i18n::tr("chat.cmd.status_usage"));

    // Slash menu filtering for `/st` ranks `/status` first (ahead of `/cost` and `/steer`).
    let first_st = super::command_specs()
        .iter()
        .find(|spec| spec.name.trim_start_matches('/').contains("st"))
        .map(|spec| spec.name);
    assert_eq!(first_st, Some("/status"));
}

/// TUI-02: `/queue` and `/queue status` are discoverable and behave consistently.
#[tokio::test]
async fn slash_queue_and_queue_status_match_and_dispatch() {
    assert!(crate::chat::active_turn::is_queue_command("/queue"));
    assert!(crate::chat::active_turn::is_queue_command("/queue status"));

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
    let bare = command_output(super::dispatch("/queue", &ctx).await);
    let status = command_output(super::dispatch("/queue status", &ctx).await);
    assert_eq!(bare, status);
    assert!(bare.contains("Queue is empty."), "{bare}");
}

/// TUI-03 & TUI-07: `/workers`, `/mouse`, `/compact` metadata and localization + `/tools` copy alignment.
#[tokio::test]
async fn slash_metadata_and_localization_match_behavior() {
    use crate::i18n::LocaleId;

    let find = |name: &str| {
        super::command_specs()
            .iter()
            .copied()
            .find(|spec| spec.name == name)
            .unwrap_or_else(|| panic!("missing spec for {name}"))
    };

    let workers = find("/workers");
    assert!(workers.args_hint.contains("status"), "{}", workers.args_hint);
    let mouse = find("/mouse");
    assert_eq!(mouse.args_hint, "[native|app]");
    let compact = find("/compact");
    assert_eq!(compact.args_hint, "[focus]");
    let queue = find("/queue");
    assert_eq!(queue.args_hint, "[status]");

    // TUI-07: `/mouse` must localize into zh-CN rather than falling back to English.
    let mouse_en = mouse.localized_description_in(LocaleId::En);
    let mouse_zh = mouse.localized_description_in(LocaleId::ZhCn);
    assert_ne!(mouse_en, mouse_zh, "/mouse must be localized in zh-CN");
    assert_eq!(
        mouse_zh,
        crate::i18n::catalog::lookup(LocaleId::ZhCn, "chat.cmd.desc.mouse")
    );

    // TUI-07: `/tools` description accurately states description and availability.
    let tools_spec = find("/tools");
    let tools_en = tools_spec.localized_description_in(LocaleId::En);
    let tools_zh = tools_spec.localized_description_in(LocaleId::ZhCn);
    assert!(
        tools_en.contains("description") && tools_en.contains("availability"),
        "{tools_en}"
    );
    assert!(!tools_en.contains("in full"), "{tools_en}");
    assert_ne!(tools_en, tools_zh, "/tools must be localized in zh-CN");
    assert_eq!(
        tools_zh,
        crate::i18n::catalog::lookup(LocaleId::ZhCn, "chat.cmd.desc.tools")
    );

    // Dispatch parity for `/workers status` and `/mouse [native|app|on|off|invalid]`.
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
    assert_eq!(
        command_output(super::dispatch("/workers status", &ctx).await),
        command_output(super::dispatch("/workers", &ctx).await)
    );
    assert!(command_output(super::dispatch("/mouse native", &ctx).await).contains("interactive TUI"));
    assert!(command_output(super::dispatch("/mouse app", &ctx).await).contains("interactive TUI"));
    assert!(command_output(super::dispatch("/mouse on", &ctx).await).contains("interactive TUI"));
    assert!(command_output(super::dispatch("/mouse off", &ctx).await).contains("interactive TUI"));
    assert!(command_output(super::dispatch("/mouse bogus", &ctx).await).contains("Usage: /mouse [native|app]"));
}

/// TUI-04: priority input prefixes (`/now`, `/priority`, `!!`) classify properly.
#[test]
fn input_prefixes_classify_priority_only_with_body() {
    use crate::chat::input_queue::{InputQueuePriority, input_priority_from_text};

    assert_eq!(
        input_priority_from_text("/now fix lint"),
        (InputQueuePriority::Priority, "fix lint".to_string())
    );
    assert_eq!(
        input_priority_from_text("/priority check build"),
        (InputQueuePriority::Priority, "check build".to_string())
    );
    assert_eq!(
        input_priority_from_text("!! stop after step 1"),
        (InputQueuePriority::Priority, "stop after step 1".to_string())
    );
    assert_eq!(
        input_priority_from_text("/now"),
        (InputQueuePriority::Normal, "/now".to_string())
    );
    assert_eq!(
        input_priority_from_text("/priority   "),
        (InputQueuePriority::Normal, "/priority   ".to_string())
    );
    assert_eq!(
        input_priority_from_text("hello world"),
        (InputQueuePriority::Normal, "hello world".to_string())
    );
}

/// TUI-08: every registered command spec has a verified execution path (either
/// handled by `dispatch` or in the explicit run-loop intercept set).
#[tokio::test]
async fn every_registered_command_has_a_handler_path() {
    let run_loop_only: BTreeSet<&str> = ["/msg", "/clear", "/new", "/compact", "/copy"].into_iter().collect();
    let sample_args = |name: &str| -> String {
        match name {
            "/bg" => "/bg inspect repo".to_string(),
            "/shell" => "/shell echo hi".to_string(),
            "/pty" => "/pty sh".to_string(),
            "/attach" => "/attach #1".to_string(),
            "/logs" => "/logs #1".to_string(),
            "/steer" => "/steer #1 continue".to_string(),
            "/kill" => "/kill #1".to_string(),
            "/approve" => "/approve #1".to_string(),
            "/deny" => "/deny #1".to_string(),
            _ => name.to_string(),
        }
    };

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

    for spec in super::command_specs() {
        if run_loop_only.contains(spec.name) {
            continue;
        }
        let probe = sample_args(spec.name);
        let result = super::dispatch(&probe, &ctx).await;
        if let CommandResult::HandledWithOutput(text) = result {
            assert!(
                !text.starts_with("Unknown command:"),
                "registered command `{}` (`{probe}`) fell through to unknown: {text}",
                spec.name
            );
        }
    }
}
