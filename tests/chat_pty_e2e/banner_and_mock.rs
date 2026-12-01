use super::*;

fn wait_for_session_list_containing(guard: &HarnessGuard, needle: &str, total: Duration) -> String {
    let deadline = Instant::now() + total;
    let mut last_stdout = String::new();
    let mut last_stderr = String::new();
    while Instant::now() < deadline {
        let output = build_chat_command_in(guard, &["--list-sessions"], &[])
            .output()
            .expect("list sessions");
        last_stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        last_stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            output.status.success(),
            "list sessions failed: status={:?}, stderr={last_stderr}",
            output.status
        );
        if last_stdout.contains(needle) {
            return last_stdout;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("session list did not contain `{needle}` within {total:?}. stdout:\n{last_stdout}\nstderr:\n{last_stderr}");
}

fn run_chat_script_in(guard: &HarnessGuard, extra_args: &[&str], extra_env: &[(&str, &str)], script: &str) -> String {
    let mut child = build_chat_command_in(guard, extra_args, extra_env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn scripted chat");
    {
        let stdin = child.stdin.as_mut().expect("scripted chat stdin");
        stdin.write_all(script.as_bytes()).expect("write scripted chat input");
        stdin.flush().expect("flush scripted chat input");
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("wait scripted chat");
    assert!(
        output.status.success(),
        "scripted chat failed: status={:?}, stdout={}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn list_sessions_in(guard: &HarnessGuard) -> String {
    let output = build_chat_command_in(guard, &["--list-sessions"], &[])
        .output()
        .expect("list sessions");
    assert!(
        output.status.success(),
        "list sessions failed: status={:?}, stdout={}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn first_saved_session_id(list_output: &str) -> String {
    list_output
        .lines()
        .find_map(|line| line.trim().split_once(" | ").map(|(id, _)| id.to_string()))
        .expect("saved session id in list output")
}

/// 1. Banner is visible on startup.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_banner_visible() {
    let (mut sg, _guard) = spawn_chat(&[], &[]);
    let session = sg.session();

    // Banner format: "prx <ver> · mock/mock" (src/chat/mod.rs:634).
    let captured = read_until_all_with_dsr(session, &["prx ", "mock/mock"], PHASE_CAP);
    assert!(
        captured.contains("prx "),
        "banner should start with `prx `, got:\n{captured}"
    );
    assert!(
        captured.contains("mock/mock"),
        "banner should include `mock/mock`, got:\n{captured}"
    );

    // Clean exit. reedline raw mode treats CR as Enter.
    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
    // SessionGuard drop runs cleanup automatically (including on panic).
}

/// 2. A user message receives a mock response carrying our sentinel.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_mock_response_with_sentinel() {
    let sentinel = "[MOCK-END-A1B2]";
    let (mut sg, _guard) = spawn_chat(&[], &[("OPENPRX_MOCK_RESPONSE", sentinel)]);
    let session = sg.session();

    // Wait for banner first so reedline is ready to consume our input.
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    // Send a user line. reedline expects CR for Enter under raw mode.
    session.send("hello\r").expect("send hello");

    // Mock provider returns our sentinel verbatim.
    let captured = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(captured.contains(sentinel), "mock response should contain `{sentinel}`");

    // Clean exit.
    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

/// 3. `/exit` slash command terminates the session cleanly.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_exit_command_clean() {
    let (mut sg, _guard) = spawn_chat(&[], &[]);
    let session = sg.session();

    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    session.send("/exit\r").expect("send /exit");
    // Requires Exited(_, 0): a non-zero or signal exit after /exit fails here.
    wait_for_graceful_exit(session);
}

/// Chat tracing must move to `chat.log` before configuration is loaded. If it
/// stays on stderr until the TUI starts, those startup lines sit behind the
/// alternate screen and are revealed as stale terminal output on exit.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_redirects_startup_tracing_before_tui() {
    let guard = new_harness_guard().expect("build chat harness");
    let cmd = build_chat_command_in(&guard, &[], &[("PRX_TUI", "1"), ("RUST_LOG", "info")]);
    let mut sg = SessionGuard::new(spawn_chat_command(cmd));
    let session = sg.session();

    let captured = read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    assert!(
        !captured.contains("Config loaded") && !captured.contains("openprx::config::schema"),
        "startup tracing must not be written to the chat terminal:\n{captured}"
    );

    session.send("\x04").expect("send Ctrl-D");
    wait_for_graceful_exit(session);

    let log_path = guard.config_dir.join("chat.log");
    let log = std::fs::read_to_string(&log_path).expect("read redirected chat.log");
    assert!(
        !guard.home_dir.join(".openprx/chat.log").exists(),
        "an explicit config directory must not write the default HOME log"
    );
    assert!(
        log.contains("Config loaded"),
        "startup tracing should be retained in chat.log, got:\n{log}"
    );
}

/// 4. Double Ctrl-C exits the session — *both* the user-visible
/// `Exiting...` banner AND a fully-terminated process within the agreed
/// timeout. No fallback escalation (Ctrl-D / SIGHUP) is allowed; this
/// test is the regression detector for the runtime-drop hang bug.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_double_ctrl_c_exit() {
    let (mut sg, _guard) = spawn_chat(&[], &[]);
    let session = sg.session();

    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    // First SIGINT — at idle this just stamps last_ctrlc_ms (see
    // src/chat/mod.rs:804). Within DOUBLE_CTRLC_WINDOW_MS a second SIGINT
    // must trigger graceful shutdown.
    session
        .get_process_mut()
        .signal(expectrl::Signal::SIGINT)
        .expect("first SIGINT");
    std::thread::sleep(Duration::from_millis(100));
    session
        .get_process_mut()
        .signal(expectrl::Signal::SIGINT)
        .expect("second SIGINT");

    let captured = read_until_with_dsr(session, "Exiting...", PHASE_CAP);
    assert!(
        captured.contains("Exiting..."),
        "expected `Exiting...` after double Ctrl-C, captured:\n{captured}"
    );

    // ── Real exit contract: process must terminate ─────────────────────
    // The full double-Ctrl-C contract is: print `Exiting...` AND exit.
    // Previously the suite escalated via Ctrl-D / SIGHUP because reedline
    // parks in `spawn_blocking` on stdin; the runtime drop in `main` now
    // bounds that wait via `runtime.shutdown_timeout` (see main.rs's
    // `RUNTIME_SHUTDOWN_TIMEOUT`). If this assertion fails, the hang bug
    // has regressed.
    wait_for_graceful_exit(session);
}

/// 5. `--plain` mode means the mock response is emitted without ANSI color
/// escapes wrapping it. Cursor-positioning / DSR replies from reedline are
/// tolerated; what we assert is the absence of SGR colour codes in the
/// window between sending input and seeing the mock sentinel.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_plain_mode_no_ansi() {
    let sentinel = "[MOCK-PLAIN-C3D4]";
    let (mut sg, _guard) = spawn_chat(&["--plain"], &[("OPENPRX_MOCK_RESPONSE", sentinel), ("PRX_TUI", "1")]);
    let session = sg.session();

    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    session.send("hi\r").expect("send hi");
    let captured = read_until_with_dsr(session, sentinel, PHASE_CAP);

    // Inspect only the contiguous run of bytes immediately surrounding the
    // sentinel — i.e. the chat renderer's output for that line. reedline's
    // prompt elsewhere in the stream is allowed to emit SGR codes
    // (reedline's responsibility, not the chat plain-mode contract).
    //
    // The sentinel arrives on its own logical line: scan back to the
    // nearest newline or CSI cursor-positioning sequence, scan forward
    // similarly, and assert that slice has no SGR-coloured runs.
    let sentinel_pos = captured.rfind(sentinel).expect("sentinel was found above");
    // Scan backwards up to 256 bytes or to a newline / CR.
    let lookback_start = sentinel_pos.saturating_sub(256);
    let lookback = &captured[lookback_start..sentinel_pos];
    let start = lookback
        .rfind(['\n', '\r'])
        .map_or(lookback_start, |i| lookback_start + i + 1);
    // Scan forwards up to 256 bytes or to a newline / CR.
    let end_window = sentinel_pos + sentinel.len();
    let lookahead_end = (end_window + 256).min(captured.len());
    let lookahead = &captured[end_window..lookahead_end];
    let end = lookahead.find(['\n', '\r']).map_or(lookahead_end, |i| end_window + i);
    let line_window = &captured[start..end];

    let sgr_color = regex::Regex::new(r"\x1b\[[0-9;]*m").expect("sgr regex");
    let matches: Vec<&str> = sgr_color.find_iter(line_window).map(|m| m.as_str()).collect();
    assert!(
        matches.is_empty(),
        "SGR colour codes wrap the mock response under --plain: {matches:?}\nresponse line: {line_window:?}"
    );
    assert!(
        !captured.contains("\x1b[?2004h"),
        "--plain must bypass TerminalGuard/TUI even when PRX_TUI=1; captured bracketed-paste enable in:\n{captured}"
    );
    assert!(
        !captured.contains("PRX Chat |")
            && !captured.contains("Ctrl+G sessions")
            && !captured.contains("Ctrl+O transcript")
            && !captured.contains("Ctrl+R reverse-search")
            && !captured.contains("Ctrl+X Ctrl+E edit")
            && !captured.contains("Shift+Tab mode")
            && !captured.contains("mode:")
            && !captured.contains("auth:")
            && !captured.contains("attached #")
            && !captured.contains("transcript "),
        "--plain must not render TUI chrome or child viewport headers; captured:\n{captured}"
    );
    assert!(
        !captured.contains("/ 1M tok") && !captured.contains("/ 10M tok"),
        "--plain must not render status-bar context window chrome; captured:\n{captured}"
    );

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_plain_diff_no_tui_chrome() {
    let (mut sg, _guard) = spawn_chat(&["--plain"], &[("PRX_TUI", "1")]);
    let session = sg.session();

    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    session.send("/diff\r").expect("send /diff");
    let captured = read_until_with_dsr(session, "diff unavailable:", PHASE_CAP);
    assert!(
        !captured.contains("PRX Chat |")
            && !captured.contains("Ctrl+G sessions")
            && !captured.contains("diff workspace diff")
            && !captured.contains("attached #0"),
        "--plain /diff must emit plain text only, not TUI chrome; captured:\n{captured}"
    );

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_plain_attach_no_tui_chrome() {
    let guard = new_harness_guard().expect("harness guard");
    let output = run_chat_script_in(
        &guard,
        &["--plain"],
        &[("PRX_TUI", "1"), ("OPENPRX_MOCK_RESPONSE", "ATTACH_UNUSED")],
        "/attach 1\n/exit\n",
    );
    assert!(
        output.contains("Attach failed"),
        "plain /attach should run the attach handler and fail visibly for a missing child session; output:\n{output}"
    );
    assert!(
        !output.contains("PRX Chat |")
            && !output.contains("Ctrl+G sessions")
            && !output.contains("attached #")
            && !output.contains("child viewport")
            && !output.contains("diff workspace diff"),
        "--plain /attach must not render TUI chrome; output:\n{output}"
    );
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_plain_file_mention_no_tui_chrome() {
    let sentinel = "[MOCK-FILE-MENTION-OK]";
    let guard = new_harness_guard().expect("harness guard");
    std::fs::write(guard.workspace_dir.join("note.txt"), "file mention body").expect("write mention file");
    let mut sg = spawn_chat_in(
        &guard,
        &["--plain"],
        &[("PRX_TUI", "1"), ("OPENPRX_MOCK_RESPONSE", sentinel)],
    );
    let session = sg.session();

    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    session.send("please read @note.txt\r").expect("send mention");
    let captured = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(captured.contains(sentinel), "mock response should contain `{sentinel}`");
    assert!(
        !captured.contains("PRX Chat |")
            && !captured.contains("Ctrl+G sessions")
            && !captured.contains("attached #")
            && !captured.contains("diff workspace diff"),
        "--plain @path must not render TUI chrome; captured:\n{captured}"
    );

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_plain_resume_list_no_tui_chrome() {
    let guard = new_harness_guard().expect("harness guard");

    let _ = run_chat_script_in(
        &guard,
        &["--plain"],
        &[("OPENPRX_MOCK_RESPONSE", "LIST_REPLY")],
        "list me\n/exit\n",
    );

    let output = run_chat_script_in(&guard, &["--plain"], &[], "/resume\n/exit\n");
    assert!(
        output.contains("Saved chat sessions:"),
        "plain /resume should emit the text session list; output:\n{output}"
    );
    assert!(
        output.contains("Resume with: /resume <ID> or /resume last"),
        "plain /resume should include text resume instructions; output:\n{output}"
    );
    assert!(
        !output.contains("PRX Chat |")
            && !output.contains("Saved chat sessions (/resume)")
            && !output.contains("Ctrl+G sessions")
            && !output.contains("attached #")
            && !output.contains("diff workspace diff"),
        "--plain /resume list must not render TUI chrome; output:\n{output}"
    );
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_plain_resume_command_switches_saved_session_no_tui_chrome() {
    let guard = new_harness_guard().expect("harness guard");

    let _ = run_chat_script_in(
        &guard,
        &["--plain"],
        &[("OPENPRX_MOCK_RESPONSE", "ALPHA_REPLY")],
        "alpha question\n/exit\n",
    );
    let alpha_id = first_saved_session_id(&list_sessions_in(&guard));

    // Interactive PTY: /resume is deferred while the beta turn is pending, and
    // /cost is not. A single stdin burst can therefore print cost for the empty
    // beta session before the resume marker. Wait for the marker first.
    let mut sg = spawn_chat_in(
        &guard,
        &["--plain"],
        &[("PRX_TUI", "1"), ("OPENPRX_MOCK_RESPONSE", "BETA_REPLY")],
    );
    let session = sg.session();
    let mut output = read_until_with_dsr(session, "mock/mock", PHASE_CAP);

    session.send("beta question\r").expect("send beta question");
    output.push_str(&read_until_with_dsr(session, "BETA_REPLY", PHASE_CAP));

    session.send(format!("/resume {alpha_id}\r")).expect("send /resume");
    output.push_str(&read_until_with_dsr(session, "Resumed saved chat session", PHASE_CAP));
    assert!(
        output.contains("Resumed saved chat session"),
        "resume confirmation missing; output:\n{output}"
    );

    session.send("/cost\r").expect("send /cost");
    output.push_str(&read_until_with_dsr(session, "Turns:        2", PHASE_CAP));
    assert!(
        output.contains("Turns:        2"),
        "cost after /resume should reflect alpha session's exact two persisted turns; output:\n{output}"
    );
    assert!(
        !output.contains("PRX Chat |")
            && !output.contains("Ctrl+G sessions")
            && !output.contains("attached #")
            && !output.contains("diff workspace diff"),
        "--plain /resume must not render TUI chrome; output:\n{output}"
    );

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_plain_continue_resumes_last_session_no_tui_chrome() {
    let guard = new_harness_guard().expect("harness guard");

    let _ = run_chat_script_in(
        &guard,
        &["--plain"],
        &[("OPENPRX_MOCK_RESPONSE", "CONTINUE_REPLY")],
        "continue question\n/exit\n",
    );
    let output = run_chat_script_in(
        &guard,
        &["--plain", "--continue"],
        &[("PRX_TUI", "1"), ("OPENPRX_MOCK_RESPONSE", "CONTINUE_SECOND")],
        "/cost\n/exit\n",
    );

    assert!(
        output.contains("Turns:        2"),
        "--continue should resume last saved chat session; output:\n{output}"
    );
    assert!(
        !output.contains("PRX Chat |")
            && !output.contains("Ctrl+G sessions")
            && !output.contains("attached #")
            && !output.contains("diff workspace diff"),
        "--plain --continue must not render TUI chrome; output:\n{output}"
    );
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_plain_branch_forks_prefix_no_tui_chrome() {
    let guard = new_harness_guard().expect("harness guard");

    let _ = run_chat_script_in(
        &guard,
        &["--plain"],
        &[("OPENPRX_MOCK_RESPONSE", "BRANCH_SOURCE_REPLY")],
        "branch source\n/exit\n",
    );
    let source_id = first_saved_session_id(&list_sessions_in(&guard));

    let output = run_chat_script_in(
        &guard,
        &["--plain"],
        &[("PRX_TUI", "1"), ("OPENPRX_MOCK_RESPONSE", "BRANCH_UNUSED_REPLY")],
        &format!("/resume {source_id}\n/branch 1\n/cost\n/exit\n"),
    );

    assert!(
        output.contains("Created branch"),
        "branch confirmation missing; output:\n{output}"
    );
    assert!(
        output.contains("Turns:        1"),
        "cost after /branch 1 should reflect the forked one-turn prefix; output:\n{output}"
    );
    assert!(
        !output.contains("PRX Chat |")
            && !output.contains("Ctrl+G sessions")
            && !output.contains("attached #")
            && !output.contains("diff workspace diff"),
        "--plain /branch must not render TUI chrome; output:\n{output}"
    );
}

/// Write `level` as `[autonomy] level` into the harness config, keeping every
/// other key; the defaults are serialized first when no config exists yet.
fn set_chat_autonomy_level(guard: &HarnessGuard, level: &str) {
    let path = guard.config_dir.join("config.toml");
    let mut document = if path.exists() {
        toml::from_str::<toml::Value>(&std::fs::read_to_string(&path).expect("test: read chat config"))
            .expect("test: parse chat config")
    } else {
        toml::Value::try_from(openprx::config::Config::default()).expect("test: serialize chat defaults")
    };
    document
        .as_table_mut()
        .expect("test: chat config table")
        .entry("autonomy")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .expect("test: autonomy table")
        .insert("level".to_string(), toml::Value::String(level.to_string()));
    std::fs::write(&path, toml::to_string(&document).expect("test: encode chat config"))
        .expect("test: write chat config");
}

/// Save a one-exchange (two-message) plain chat session and return its id.
fn saved_two_message_session(guard: &HarnessGuard) -> String {
    let _ = run_chat_script_in(
        guard,
        &["--plain"],
        &[("OPENPRX_MOCK_RESPONSE", "REWIND_SOURCE_REPLY")],
        "rewind source\n/exit\n",
    );
    first_saved_session_id(&list_sessions_in(guard))
}

fn assert_no_tui_chrome(output: &str, what: &str) {
    assert!(
        !output.contains("PRX Chat |")
            && !output.contains("Ctrl+G sessions")
            && !output.contains("attached #")
            && !output.contains("diff workspace diff"),
        "--plain {what} must not render TUI chrome; output:\n{output}"
    );
}

/// At Full, plain `/rewind` trims the session at once, with no prompt; below
/// Full, plain mode has no prompt to show and an env override cannot stand in
/// for one, so the session stays unchanged.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_plain_rewind_applies_at_full_and_fails_closed_below() {
    let full = new_harness_guard().expect("harness guard");
    set_chat_autonomy_level(&full, "full");
    let source_id = saved_two_message_session(&full);
    let output = run_chat_script_in(
        &full,
        &["--plain"],
        &[("PRX_TUI", "1"), ("OPENPRX_MOCK_RESPONSE", "REWIND_UNUSED_REPLY")],
        &format!("/resume {source_id}\n/rewind 1\n/cost\n/exit\n"),
    );
    assert!(
        output.contains(&format!("Rewound chat session {source_id} to 1 messages.")),
        "plain /rewind at Full must report the applied rewind; output:\n{output}"
    );
    assert!(
        output.contains("Turns:        1"),
        "plain /rewind 1 at Full must leave one message before the next prompt; output:\n{output}"
    );
    assert!(
        !output.contains("Confirm rewind") && !output.contains("requires interactive confirmation"),
        "plain /rewind at Full must not ask for confirmation; output:\n{output}"
    );
    assert_no_tui_chrome(&output, "/rewind at Full");

    let supervised = new_harness_guard().expect("harness guard");
    set_chat_autonomy_level(&supervised, "supervised");
    let source_id = saved_two_message_session(&supervised);
    let output = run_chat_script_in(
        &supervised,
        &["--plain"],
        &[
            ("PRX_TUI", "1"),
            ("OPENPRX_APPROVAL_OVERRIDE", "allow"),
            ("OPENPRX_MOCK_RESPONSE", "REWIND_UNUSED_REPLY"),
        ],
        &format!("/resume {source_id}\n/rewind 0\n/cost\n/exit\n"),
    );
    assert!(
        output
            .contains("Rewind requires interactive confirmation; unavailable in this mode. Current session unchanged."),
        "plain /rewind below Full must fail closed before any env override path; output:\n{output}"
    );
    assert!(
        output.contains("Turns:        2"),
        "plain /rewind below Full must leave the resumed two-message session unchanged; output:\n{output}"
    );
    assert_no_tui_chrome(&output, "/rewind below Full");
}

/// At Full, plain `/apply` writes the proposed diff at once, with no prompt;
/// below Full, plain mode has no prompt to show and an env override cannot
/// stand in for one, so the workspace stays unchanged.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_plain_apply_applies_at_full_and_fails_closed_below() {
    let assistant_patch = "```diff\n--- a/apply.txt\n+++ b/apply.txt\n@@ -1 +1 @@\n-old\n+new\n```";

    let full = new_harness_guard().expect("harness guard");
    set_chat_autonomy_level(&full, "full");
    let target = full.workspace_dir.join("apply.txt");
    std::fs::write(&target, "old\n").expect("seed apply target");
    let output = run_chat_script_in(
        &full,
        &["--plain"],
        &[("PRX_TUI", "1"), ("OPENPRX_MOCK_RESPONSE", assistant_patch)],
        "please propose a patch\n/apply\n/exit\n",
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("read target"),
        "new\n",
        "plain /apply at Full must write the diff before the next prompt; output:\n{output}"
    );
    assert!(
        !output.contains("Confirm diff apply")
            && !output.contains("requires interactive TUI approval")
            && !output.contains("Workspace unchanged"),
        "plain /apply at Full must not ask for confirmation or report an unchanged workspace; output:\n{output}"
    );
    assert_no_tui_chrome(&output, "/apply at Full");

    let supervised = new_harness_guard().expect("harness guard");
    set_chat_autonomy_level(&supervised, "supervised");
    let target = supervised.workspace_dir.join("apply.txt");
    std::fs::write(&target, "old\n").expect("seed apply target");
    let output = run_chat_script_in(
        &supervised,
        &["--plain"],
        &[
            ("PRX_TUI", "1"),
            ("OPENPRX_APPROVAL_OVERRIDE", "allow"),
            ("OPENPRX_MOCK_RESPONSE", assistant_patch),
        ],
        "please propose a patch\n/apply\n/exit\n",
    );
    assert!(
        output.contains("Diff apply requires interactive TUI approval; unavailable in this mode. Workspace unchanged."),
        "plain /apply below Full must fail closed through the real sessions_redraw_handle gate; output:\n{output}"
    );
    assert_eq!(
        std::fs::read_to_string(&target).expect("read target"),
        "old\n",
        "OPENPRX_APPROVAL_OVERRIDE=allow must not let plain /apply below Full mutate files"
    );
    assert_no_tui_chrome(&output, "/apply below Full");
}

/// 6. East Asian wide (CJK) characters in the mock response must appear contiguously
/// — no phantom space between each character (regression guard for the
/// `insert_before` wide-char bug fixed by enabling the `scrolling-regions`
/// ratatui feature).
///
/// We use `--plain` mode (reedline + `BufRead`) so the response lands on
/// stdout verbatim, which lets the PTY scraper check the raw byte sequence.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_wide_characters_response_no_extra_spaces() {
    // The mock response: 6 wide CJK chars with no ASCII filler in between.
    // If the wide-char bug is present, the captured output will contain one
    // space after each glyph.
    let response = "\u{ac00}\u{ac01}\u{ac02}\u{ac03}\u{ac04}\u{ac05}PRX";
    let (mut sg, _guard) = spawn_chat(&["--plain"], &[("OPENPRX_MOCK_RESPONSE", response)]);
    let session = sg.session();

    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    session.send("hi\r").expect("send hi");
    // Wait for the response suffix so a partial CJK prefix cannot end the capture.
    let captured = read_until_with_dsr(session, "PRX", PHASE_CAP);

    // Strip ANSI escape sequences from the captured buffer so we compare
    // plain text only. The DSR reply (`ESC[1;1R`) and reedline SGR codes
    // would otherwise pollute the search.
    let ansi_re = regex::Regex::new(r"\x1b\[[^a-zA-Z]*[a-zA-Z]").expect("ansi regex");
    let plain = ansi_re.replace_all(&captured, "").to_string();

    // The wide-char substring must appear as a contiguous run (no spaces).
    assert!(
        plain.contains("\u{ac00}\u{ac01}\u{ac02}\u{ac03}\u{ac04}\u{ac05}PRX"),
        "wide-char response should contain the six wide chars contiguously (no inter-character \
         spaces). Plain output: {plain:?}"
    );
    // Explicit negative: spaces between consecutive CJK chars would indicate
    // the phantom-space bug has regressed.
    assert!(
        !plain.contains("\u{ac00} \u{ac01}") && !plain.contains("\u{ac01} \u{ac02}"),
        "phantom spaces detected between CJK chars in response. Plain output: {plain:?}"
    );

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_pure_mock_response_works() {
    // Pure mode + mock provider: user input -> driver streams ->
    // reducer StreamCompleted -> SaveSession Effect -> memory.store (this test only
    // asserts the sentinel renders to the PTY; persistence is covered by unit tests).
    let sentinel = "[MOCK-PURE]";
    let (mut sg, _guard) = spawn_chat(&[], &[("OPENPRX_MOCK_RESPONSE", sentinel)]);
    let session = sg.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));
    session.send("hi\r").expect("send hi");
    let captured = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        captured.contains(sentinel),
        "the mock reply must render in Pure mode. captured:\n{captured}"
    );
    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_pure_tool_call_completes() {
    // Pure mode + the real tools_registry: the driver must attach tools_registry by
    // default for the tool turn to close the loop.
    let sentinel = "[MOCK-PURE-TOOL-ROUND-2]";
    let (mut sg, _guard) = spawn_chat(
        &[],
        &[
            ("OPENPRX_MOCK_RESPONSE", sentinel),
            ("OPENPRX_MOCK_TOOL_CALL", "memory_recall:{\"query\":\"hi\",\"limit\":3}"),
        ],
    );
    let session = sg.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));
    session.send("hi\r").expect("send hi");
    let captured = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        captured.contains(sentinel),
        "the Pure-mode driver tool-call loop must return the final sentinel. captured:\n{captured}"
    );
    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

/// chat::run level integration test — runs a full Pure-mode turn plus /exit and checks the
/// reducer's single-source persistence path. Reducer unit tests on their own cannot reach the
/// exit branch of the chat::run main loop; this test walks the full path through a real PTY.
#[test]
#[serial(prx_chat_pty)]
fn s4_a_p1_pure_exit_after_turn_chat_run_level() {
    let sentinel = "[MOCK-PURE-EXIT]";
    let (mut sg, _guard) = spawn_chat(&[], &[("OPENPRX_MOCK_RESPONSE", sentinel)]);
    let session = sg.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    // turn 1: full user -> assistant final
    session.send("hi\r").expect("send hi");
    let captured1 = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        captured1.contains(sentinel),
        "Pure chat::run must render the turn 1 sentinel. captured:\n{captured1}"
    );

    // /exit must go through the chat::run main-loop break + legacy_exit_save_enabled=false path
    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

/// P4a: detached Redux turns are finalized by the outer event pump while
/// visible admission remains N=1. Two sequential turns must complete and exit
/// cleanly through the same PTY transcript path as the P3c runtime.
#[test]
#[serial(prx_chat_pty)]
fn p4a_event_pump_two_sequential_turns_complete_and_exit() {
    let sentinel = "[MOCK-P4A-SEQUENTIAL]";
    let first_message = "p4a first visible turn";
    let second_message = "p4a second visible turn";
    let (mut sg, _guard) = spawn_chat(&[], &[("OPENPRX_MOCK_RESPONSE", sentinel)]);
    let session = sg.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    session
        .send(format!("{first_message}\r").as_str())
        .expect("send first turn");
    let first = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        first.contains(sentinel),
        "P4a first turn should complete. captured:\n{first}"
    );

    session
        .send(format!("{second_message}\r").as_str())
        .expect("send second turn");
    let second = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        second.contains(sentinel),
        "P4a second sequential turn should complete. captured:\n{second}"
    );

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

/// A later ordinary conversation turn has provider history but no external
/// target or failed work. The real Chat path must serve it through the model
/// instead of turning the presence of history into a Clarify terminal.
#[test]
#[serial(prx_chat_pty)]
fn ordinary_plain_second_turn_reaches_the_serving_model() {
    let sentinel = "[MOCK-PLAIN-CONVERSATION]";
    let (mut sg, _guard) = spawn_chat(&[], &[("OPENPRX_MOCK_RESPONSE", sentinel)]);
    let session = sg.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    session.send("hello\r").expect("send first plain turn");
    let first = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        first.contains(sentinel),
        "first plain turn should reach the model: {first}"
    );

    session.send("thanks\r").expect("send second plain turn");
    let second = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        second.contains(sentinel),
        "second plain turn with conversation history should reach the model: {second}"
    );

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

/// The default decision policy must serve a plain turn without an operator
/// capability declaration for the selected model. The mock's zero tariff is
/// test accounting only; the causal tree and provider capability catalog stay
/// exactly at their defaults.
#[test]
#[serial(prx_chat_pty)]
fn default_config_plain_turn_reaches_the_model_without_a_model_declaration() {
    let sentinel = "[MOCK-DEFAULT-CONFIG]";
    let guard = new_harness_guard().expect("build default-config chat harness");
    let defaults = openprx::config::Config::default();
    let mut config = defaults.clone();
    config.cost.prices.insert(
        "mock/mock".to_string(),
        openprx::config::schema::ModelPricing {
            input: 0.0,
            output: 0.0,
            cache_write: 0.0,
            cache_read: 0.0,
        },
    );
    assert_eq!(config.decision_engine, defaults.decision_engine);
    assert_eq!(config.providers.models, defaults.providers.models);
    assert!(
        config.providers.models.is_empty(),
        "default config has no model declarations"
    );
    std::fs::write(
        guard.config_dir.join("config.toml"),
        toml::to_string_pretty(&config).expect("serialize default decision fixture"),
    )
    .expect("write default decision fixture");

    let command = build_unprepared_chat_command_in(&guard, &[], &[("OPENPRX_MOCK_RESPONSE", sentinel)]);
    let mut session_guard = SessionGuard::new(spawn_chat_command(command));
    let session = session_guard.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    session.send("hello\r").expect("send default-config plain turn");
    let captured = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        captured.contains(sentinel),
        "a default-config plain turn should reach the model instead of Clarify: {captured}"
    );

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_session_resume_last_restores_saved_turns() {
    let first_response = "[MOCK-RESUME-FIRST]";
    let second_response = "[MOCK-RESUME-SECOND]";
    let first_message = format!("resume-check-{}", std::process::id());

    let guard = new_harness_guard().expect("build chat harness");
    let captured = run_chat_script_in(
        &guard,
        &[],
        &[("OPENPRX_MOCK_RESPONSE", first_response)],
        &format!("{first_message}\n/exit\n"),
    );
    assert!(
        captured.contains(first_response),
        "first scripted chat process should complete turn before resume test. captured:\n{captured}"
    );
    let before_stdout = wait_for_session_list_containing(&guard, &first_message, PHASE_CAP);
    assert!(
        before_stdout.contains(&first_message) && before_stdout.contains("2 turns"),
        "first session should be saved with one user/assistant pair. stdout:\n{before_stdout}"
    );

    let captured2 = run_chat_script_in(
        &guard,
        &["--session", "last"],
        &[("OPENPRX_MOCK_RESPONSE", second_response)],
        "resume followup\n/exit\n",
    );
    assert!(
        captured2.contains(second_response),
        "resumed scripted chat process should complete follow-up turn. captured:\n{captured2}"
    );

    let after_stdout = wait_for_session_list_containing(&guard, &first_message, PHASE_CAP);
    assert!(
        after_stdout.contains(&first_message) && after_stdout.contains("4 turns"),
        "`--session last` should append the follow-up to the original saved session. stdout:\n{after_stdout}"
    );
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_pure_double_ctrl_c_exits_cleanly() {
    // A double Ctrl+C must not hang round 2 in Pure mode.
    let (mut sg, _guard) = spawn_chat(&[], &[]);
    let session = sg.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    session
        .get_process_mut()
        .signal(expectrl::Signal::SIGINT)
        .expect("first SIGINT");
    std::thread::sleep(Duration::from_millis(100));
    session
        .get_process_mut()
        .signal(expectrl::Signal::SIGINT)
        .expect("second SIGINT");

    let captured = read_until_with_dsr(session, "Exiting...", PHASE_CAP);
    assert!(
        captured.contains("Exiting..."),
        "a double Ctrl+C must print Exiting... in Pure mode; captured:\n{captured}"
    );
    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_s4_a_0_ratatui_banner_visible_via_real_path() {
    // PRX_TUI=1 forces the real ratatui path. The banner is written into the main-screen
    // scrollback through insert_before, so the PTY scraper can pick up "mock/mock".
    let (mut sg, _guard) = spawn_chat(&[], &[("PRX_TUI", "1")]);
    let session = sg.session();

    let captured = read_until_all_with_dsr(session, &["prx ", "mock/mock"], PHASE_CAP);
    assert!(
        captured.contains("prx "),
        "banner must start with `prx `, got:\n{captured}"
    );
    assert!(
        captured.contains("mock/mock"),
        "banner must contain `mock/mock`, got:\n{captured}"
    );

    // Exit with a double Ctrl+C (/exit also works on the ratatui path, but after sending
    // \r ratatui's raw-mode line discipline differs from reedline's, so SIGINT*2 is more
    // reliable).
    session
        .get_process_mut()
        .signal(expectrl::Signal::SIGINT)
        .expect("first SIGINT");
    std::thread::sleep(Duration::from_millis(100));
    session
        .get_process_mut()
        .signal(expectrl::Signal::SIGINT)
        .expect("second SIGINT");
    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_s4_a_0_ratatui_mock_response_via_real_path() {
    // On the real ratatui path: user input -> the mock provider streams back the sentinel
    // -> ratatui insert_before's the ConversationLine::Assistant onto the main screen. The
    // PTY scraper must see the sentinel on the main screen.
    let sentinel = "[S4A0-RATATUI-MOCK]";
    let (mut sg, _guard) = spawn_chat(&[], &[("OPENPRX_MOCK_RESPONSE", sentinel), ("PRX_TUI", "1")]);
    let session = sg.session();

    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(300));

    // In ratatui raw mode Enter is still \r (crossterm KeyCode::Enter).
    session.send("hi\r").expect("send hi");
    let captured = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        captured.contains(sentinel),
        "the mock reply must render on the real ratatui path. captured:\n{captured}"
    );

    session
        .get_process_mut()
        .signal(expectrl::Signal::SIGINT)
        .expect("first SIGINT");
    std::thread::sleep(Duration::from_millis(100));
    session
        .get_process_mut()
        .signal(expectrl::Signal::SIGINT)
        .expect("second SIGINT");
    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_ratatui_resume_picker_selects_saved_session() {
    let guard = new_harness_guard().expect("harness guard");

    let _ = run_chat_script_in(
        &guard,
        &["--plain"],
        &[("OPENPRX_MOCK_RESPONSE", "ALPHA_REPLY")],
        "alpha one\nalpha two\n/exit\n",
    );
    let _ = run_chat_script_in(
        &guard,
        &["--plain"],
        &[("OPENPRX_MOCK_RESPONSE", "BETA_REPLY")],
        "beta one\n/exit\n",
    );

    let mut sg = spawn_chat_in(&guard, &[], &[("PRX_TUI", "1"), ("OPENPRX_MOCK_RESPONSE", "UNUSED")]);
    let session = sg.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(300));

    session.send("/resume\r").expect("send /resume");
    let picker = read_until_with_dsr(session, "Saved chat sessions (/resume)", PHASE_CAP);
    assert!(
        picker.contains("Saved chat sessions (/resume)"),
        "TUI /resume should open saved-session picker overlay; captured:\n{picker}"
    );

    session.send("\x1b[B\r").expect("select older saved session");
    let resumed = read_until_with_dsr(session, "Resumed saved chat session", PHASE_CAP);
    assert!(
        resumed.contains("Resumed saved chat session"),
        "picker Enter should resume the selected saved session; captured:\n{resumed}"
    );

    session.send("/cost\r").expect("send /cost");
    let cost = read_until_with_dsr(session, "Turns:        4", PHASE_CAP);
    assert!(
        cost.contains("Turns:        4"),
        "selected alpha session should have four persisted turns; captured:\n{cost}"
    );

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}
