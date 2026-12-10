use super::*;

#[test]
#[serial(prx_chat_pty)]
fn test_chat_s4_a_0_ratatui_double_ctrl_c_exit_via_real_path() {
    // Double Ctrl+C exit semantics on the real ratatui path — the
    // `KeyDispatch::InterruptTurn` branch inside `run_tui_unified_loop` plus the
    // shutdown.cancel() path.
    let (mut sg, _guard) = spawn_chat(&[], &[("PRX_TUI", "1")]);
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

    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_first_ctrl_c_key_on_an_empty_input_asks_before_exiting() {
    // The Ctrl+C key (not the signal) on an idle, empty input: the first press
    // only asks on the status line, the chat stays up, and a second press
    // inside the window exits.
    let (mut sg, _guard) = spawn_chat(&[], &[("PRX_TUI", "1")]);
    let session = sg.session();

    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));

    session.send("\x03").expect("first Ctrl+C key");
    let asked = read_until_with_dsr(session, "Press Ctrl+C again to exit", PHASE_CAP);
    assert!(
        asked.contains("Press Ctrl+C again to exit"),
        "the status line asks for a second press: {asked}"
    );

    session.send("\x03").expect("second Ctrl+C key");
    wait_for_graceful_exit(session);
}

#[test]
#[serial(prx_chat_pty)]
fn test_chat_s4_a_6_pure_snapshot_renders_banner_via_real_path() {
    // Real ratatui path + Pure mode. The banner is written into ui.conversation_lines by
    // the reducer's SystemMessageAdded, the dispatcher pushes the snapshot to the watch,
    // and run_tui_unified_loop reads it through RenderSource::Snapshot and insert_before's
    // it onto the main screen — the PTY scraper must pick up the "mock/mock" string.
    let (mut sg, _guard) = spawn_chat(&[], &[("PRX_TUI", "1")]);
    let session = sg.session();

    let captured = read_until_all_with_dsr(session, &["prx ", "mock/mock"], PHASE_CAP);
    assert!(
        captured.contains("prx "),
        "banner must start with `prx `, got:\n{captured}"
    );
    assert!(
        captured.contains("mock/mock"),
        "the banner must contain `mock/mock` on the Pure-mode real ratatui path, got:\n{captured}"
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
fn test_chat_s4_a_6_pure_snapshot_mock_response_via_real_path() {
    // Streaming mock reply on the Pure mode + real ratatui path:
    // user input -> drive_start_turn_stream dispatches StreamChunkReceived /
    // StreamCompleted -> the reducer pushes ConversationLine::Assistant ->
    // the dispatcher pushes a UiSnapshot -> run_tui_unified_loop insert_before's the
    // main screen.
    let sentinel = "[S4A6-PURE-RATATUI]";
    let (mut sg, _guard) = spawn_chat(&[], &[("OPENPRX_MOCK_RESPONSE", sentinel), ("PRX_TUI", "1")]);
    let session = sg.session();

    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(300));

    session.send("hi\r").expect("send hi");
    let captured = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        captured.contains(sentinel),
        "the mock reply must render on the Pure ratatui real path. captured:\n{captured}"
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
fn test_chat_s4_a_6_pure_snapshot_tool_call_via_real_path() {
    // Tool turn loop on the Pure mode + real ratatui path:
    // round one, the LLM dispatches ToolStarted -> the reducer pushes ToolResult Running ->
    // the driver runs the tool -> ToolFinished -> the reducer updates ToolResult to Done ->
    // round two, the LLM emits the final sentinel.
    let sentinel = "[S4A6-PURE-TOOL]";
    let (mut sg, _guard) = spawn_chat(
        &[],
        &[
            ("OPENPRX_MOCK_RESPONSE", sentinel),
            ("OPENPRX_MOCK_TOOL_CALL", "memory_recall:{\"query\":\"hi\",\"limit\":3}"),
            ("PRX_TUI", "1"),
        ],
    );
    let session = sg.session();

    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(300));

    session.send("hi\r").expect("send hi");
    let captured = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        captured.contains(sentinel),
        "the Pure ratatui real-path tool-call loop must return the final sentinel. captured:\n{captured}"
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
fn test_chat_s4_a_6_pure_snapshot_wide_characters_no_extra_spaces_via_real_path() {
    // On the Pure + real ratatui path a wide-char (CJK) response must be byte-accurate,
    // with no phantom space.
    let response = "\u{ac00}\u{ac01}\u{ac02}\u{ac03}S4A6";
    let (mut sg, _guard) = spawn_chat(&[], &[("OPENPRX_MOCK_RESPONSE", response), ("PRX_TUI", "1")]);
    let session = sg.session();

    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(300));

    session.send("hi\r").expect("send hi");
    let captured = read_until_with_dsr(session, "S4A6", PHASE_CAP);
    // Strip ANSI escapes, then assert the wide chars are contiguous.
    let ansi_re = regex::Regex::new(r"\x1b\[[^a-zA-Z]*[a-zA-Z]").expect("ansi regex");
    let plain = ansi_re.replace_all(&captured, "").to_string();
    assert!(
        plain.contains("\u{ac00}\u{ac01}\u{ac02}\u{ac03}S4A6"),
        "wide chars must stay contiguous on the Pure ratatui real path, plain:\n{plain}"
    );
    assert!(
        !plain.contains("\u{ac00} \u{ac01}") && !plain.contains("\u{ac01} \u{ac02}"),
        "no phantom space may be present, plain:\n{plain}"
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

/// S5 P0-1: a full anthropic-flavor turn — several deltas + reasoning + final.
#[test]
#[serial(prx_chat_pty)]
fn s5_release_p0_1_anthropic_full_turn_via_real_path() {
    let sentinel = "[MOCK-S5-P0-1-ANTHROPIC]";
    let script = format!(
        r#"{{"chunks":[{{"delta":"Hello "}},{{"delta":"from "}},{{"delta":"anthropic "}},{{"delta":"flavor "}},{{"delta":"{sentinel}"}},{{"is_final":true}}]}}"#
    );
    let (mut sg, _guard) = spawn_chat(
        &[],
        &[
            ("OPENPRX_MOCK_SCRIPT", script.as_str()),
            ("OPENPRX_MOCK_PROVIDER_FLAVOR", "anthropic"),
        ],
    );
    let session = sg.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));
    session.send("hi\r").expect("send hi");
    let captured = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        captured.contains(sentinel),
        "the anthropic flavor must emit the sentinel. captured:\n{captured}"
    );
    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

/// S5 P0-1: an openai-flavor turn containing a tool_call — the driver must run the tool
/// and then continue the text.
#[test]
#[serial(prx_chat_pty)]
fn s5_release_p0_1_openai_tool_call_turn_via_real_path() {
    let sentinel = "[MOCK-S5-P0-1-OPENAI-DONE]";
    let script = format!(
        r#"{{"chunks":[{{"tool":{{"id":"t1","name":"memory_recall","args":"{{\"query\":\"x\",\"limit\":1}}"}}}},{{"delta":"{sentinel}"}},{{"is_final":true}}]}}"#
    );
    let (mut sg, _guard) = spawn_chat(
        &[],
        &[
            ("OPENPRX_MOCK_SCRIPT", script.as_str()),
            ("OPENPRX_MOCK_PROVIDER_FLAVOR", "openai"),
        ],
    );
    let session = sg.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));
    session.send("hi\r").expect("send hi");
    let captured = read_until_with_dsr(session, sentinel, PHASE_CAP);
    assert!(
        captured.contains(sentinel),
        "the openai-flavor tool turn must eventually emit the sentinel. captured:\n{captured}"
    );
    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

/// b2 core evidence 1, through the real binary: a single model tool call fans
/// out into three sub-agents, and all three land in the session registry.
///
/// `OPENPRX_MOCK_TOOL_CALL` (rather than `OPENPRX_MOCK_SCRIPT`) is what makes
/// this safe to run: the mock emits the tool call only on the *first* stream
/// call in the process, so the three sub-agents — which share the same provider
/// instance and therefore the same counter — get plain text and cannot fan out
/// again.
#[test]
#[serial(prx_chat_pty)]
fn b2_sessions_spawn_batch_fans_out_three_subtasks_via_real_path() {
    let sentinel = "[MOCK-B2-FANOUT-DONE]";
    let tool_call =
        r#"sessions_spawn:{"action":"spawn_batch","tasks":["b2 fan-out one","b2 fan-out two","b2 fan-out three"]}"#;
    let guard = new_harness_guard().expect("test: isolated batch fixture");
    let mut config = openprx::config::Config::default();
    // This fixture tests the batch lifecycle with an explicitly offered tool.
    // Default-chat deferred discovery is exercised by search_reachability.
    config.tool_tiering.always_include.push("sessions_spawn".to_owned());
    std::fs::write(
        guard.config_dir.join("config.toml"),
        toml::to_string_pretty(&config).expect("test: serialize batch fixture"),
    )
    .expect("test: write batch fixture");
    let mut sg = spawn_chat_in(
        &guard,
        &["--plain"],
        &[
            ("OPENPRX_MOCK_TOOL_CALL", tool_call),
            ("OPENPRX_MOCK_RESPONSE", sentinel),
        ],
    );
    let session = sg.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));
    session
        .send("Call sessions_spawn to fan this out\r")
        .expect("test: send prompt");
    read_until_with_dsr(session, sentinel, PHASE_CAP);

    session.send("/sessions\r").expect("send /sessions");
    let listed = read_until_all_with_dsr(
        session,
        &["b2 fan-out one", "b2 fan-out two", "b2 fan-out three"],
        PHASE_CAP,
    );
    for task in ["b2 fan-out one", "b2 fan-out two", "b2 fan-out three"] {
        assert!(
            listed.contains(task),
            "every member of the fan-out must be registered as its own session ({task}); captured:\n{listed}"
        );
    }

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

/// S5 P0-1: gemini-flavor cancel-mid-stream — the partial turn reaches the
/// cancelled terminal outcome and remains usable for a following command.
#[test]
#[serial(prx_chat_pty)]
fn s5_release_p0_1_gemini_cancel_midstream_via_real_path() {
    // 10 chunks * 100ms = 1s total, long enough for Ctrl+C to land mid-stream.
    let script = r#"{"chunks":[{"reasoning":"CANCEL_STREAM_READY"},{"delta":"g2 "},{"delta":"g3 "},{"delta":"g4 "},{"delta":"g5 "},{"delta":"g6 "},{"delta":"g7 "},{"delta":"g8 "},{"delta":"g9 "},{"delta":"g10"},{"is_final":true}]}"#;
    let (mut sg, _guard) = spawn_chat(
        &[],
        &[
            ("OPENPRX_MOCK_SCRIPT", script),
            ("OPENPRX_MOCK_PROVIDER_FLAVOR", "gemini"),
            ("OPENPRX_MOCK_DELAY_MS_PER_CHUNK", "100"),
            ("PRX_TUI", "1"),
        ],
    );
    let session = sg.session();
    read_until_with_dsr(session, "mock/mock", PHASE_CAP);
    drain_with_dsr(session, Duration::from_millis(200));
    session.send("hi\r").expect("send hi");
    // Live categorized Thinking status (`~5 tok` from `"CANCEL_STREAM_READY"`)
    // proves the reasoning chunk arrived while collapsed Turn Process hides raw reasoning text.
    read_until_with_dsr(session, "Thinking · ~5 tok", PHASE_CAP);
    session
        .send(expectrl::ControlCode::EndOfText)
        .expect("mid-stream Ctrl+C");
    std::thread::sleep(Duration::from_millis(250));

    session.send("/cost\r").expect("send /cost after cancellation");
    let cancelled = read_until_with_dsr(session, "Turns:        0", PHASE_CAP);
    assert!(
        cancelled.contains("Turns:        0"),
        "the cancelled partial turn must not be committed as a completed user/assistant pair; captured:\n{cancelled}"
    );
    assert!(
        !cancelled.contains("g10"),
        "the provider stream must stop before its final chunk after cancellation; captured:\n{cancelled}"
    );

    session.send("/exit\r").expect("send /exit after cancellation");
    wait_for_graceful_exit(session);
}

/// Minimal HTTP/1.1 stand-in for the daemon's chat-session mailbox.
///
/// It speaks exactly the five calls chat makes and records what arrived, which
/// is what lets the test assert on ordering (`ack` on the second pull, never the
/// first) rather than merely on the happy path.
struct FakeDaemon {
    base_url: String,
    state: std::sync::Arc<std::sync::Mutex<FakeDaemonState>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    server: Option<std::thread::JoinHandle<()>>,
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(server) = self.server.take() {
            let failed = server.join().is_err();
            if !std::thread::panicking() {
                assert!(!failed, "fake daemon thread failed before cleanup");
            }
        }
    }
}

impl FakeDaemon {
    /// Start a daemon that will hand out one assignment with `disposition`.
    fn start(assignment_id: &str, task: &str, disposition: &str) -> Self {
        Self::with_pending(Some((
            assignment_id.to_string(),
            task.to_string(),
            disposition.to_string(),
        )))
    }

    /// Start a daemon holding no work, for tests that queue it later.
    fn start_idle() -> Self {
        Self::with_pending(None)
    }

    fn with_pending(pending: Option<(String, String, String)>) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake daemon");
        let addr = listener.local_addr().expect("fake daemon addr");
        let state = std::sync::Arc::new(std::sync::Mutex::new(FakeDaemonState {
            pending,
            ..FakeDaemonState::default()
        }));
        let shared_state = std::sync::Arc::clone(&state);
        listener.set_nonblocking(true).expect("nonblocking fake daemon");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server_stop = std::sync::Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            while !server_stop.load(std::sync::atomic::Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).expect("blocking fake daemon connection");
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .expect("daemon read timeout");
                        stream
                            .set_write_timeout(Some(Duration::from_secs(2)))
                            .expect("daemon write timeout");
                        serve_one(stream, &shared_state, &server_stop);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("fake daemon accept failed: {error}"),
                }
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{}", addr.port()),
            state,
            stop,
            server: Some(server),
        }
    }

    /// Restart the daemon, as far as a chat session can tell: every
    /// registration is forgotten, and a task is waiting for whoever registers
    /// next. Nothing about this is a reconnect the *daemon* performs — it
    /// cannot, which is the whole point.
    fn restart_holding(&self, assignment_id: &str, task: &str) {
        let mut state = self.state.lock().expect("fake daemon state");
        state.forgot_registrations = true;
        state.pending = Some((assignment_id.to_string(), task.to_string(), "queue".to_string()));
    }

    fn snapshot<T>(&self, read: impl FnOnce(&FakeDaemonState) -> T) -> T {
        let guard = self.state.lock().expect("fake daemon state");
        read(&guard)
    }

    /// Wait until `ready` is satisfied, or fail with what the daemon did see.
    fn wait_for(&self, what: &str, total: Duration, ready: impl Fn(&FakeDaemonState) -> bool) {
        let deadline = Instant::now() + total;
        while Instant::now() < deadline {
            if self.snapshot(&ready) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let dump = self.snapshot(|state| {
            format!(
                "registered={:?} pulls={:?} results={:?} deregistered={}",
                state.registered_label, state.pull_acks, state.results, state.deregistered
            )
        });
        panic!("timed out waiting for {what}; fake daemon saw: {dump}");
    }
}

/// Read one request, answer it, close. Keep-alive is deliberately not offered:
/// one exchange per connection keeps this parser trivial and correct.
fn serve_one(
    mut stream: std::net::TcpStream,
    state: &std::sync::Mutex<FakeDaemonState>,
    stop: &std::sync::atomic::AtomicBool,
) {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let head_end = loop {
        if stop.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        match stream.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if let Some(at) = window(&raw, b"\r\n\r\n") {
                    break at + 4;
                }
            }
            Err(_) => return,
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
    let content_length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    while raw.len() < head_end + content_length {
        if stop.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }
    let body = String::from_utf8_lossy(&raw[head_end..]).to_string();
    let request_line = head.lines().next().unwrap_or_default().to_string();
    let (status, body) = answer(&request_line, &body, state);
    let reason = if status == 200 { "OK" } else { "Not Found" };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// Point a harness at a daemon by writing the config chat reads at startup.
fn write_daemon_config(guard: &HarnessGuard, base_url: &str) {
    // The five top-level keys have no serde default, so a config file that omits
    // them fails to deserialize before anything in it is read.
    let config = format!(
        "api_key = \"test-key\"\n\
         api_url = \"https://example.invalid/v1\"\n\
         default_provider = \"mock\"\n\
         default_model = \"mock\"\n\
         default_temperature = 0.0\n\
         \n[chat.daemon]\nurl = \"{base_url}\"\ntoken = \"operator-token\"\n\
         \n[gateway]\nrequire_pairing = false\n"
    );
    std::fs::write(guard.config_dir.join("config.toml"), config).expect("write chat config");
}

/// The whole loop: assigned in, executed here, answered back, withdrawn on exit.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_runs_daemon_assigned_work_and_reports_the_answer_back() {
    let sentinel = "ASSIGNED_REPLY_SENTINEL";
    let daemon = FakeDaemon::start("assign-1", "count the crates", "queue");
    let guard = new_harness_guard().expect("harness");
    write_daemon_config(&guard, &daemon.base_url);
    let mut sg = spawn_chat_in(&guard, &[], &[("OPENPRX_MOCK_RESPONSE", sentinel)]);
    let session = sg.session();
    // Both captures are kept: enrolment and delivery race the banner, so a
    // notice can land in either one and asserting on only the later capture
    // would make this test flaky about the very thing it is checking.
    let mut transcript = read_until_with_dsr(session, "mock/mock", PHASE_CAP);

    // Enrolment happens off the startup path, but it does happen.
    daemon.wait_for("registration", PHASE_CAP, |state| state.registered_label.is_some());
    assert_eq!(
        daemon.snapshot(|state| state.registered_label.clone()),
        Some("workspace".to_string()),
        "chat registers under its workspace name, which is what an assign_allow rule matches"
    );

    // The assignment arrives without anybody typing, is announced, and runs.
    transcript.push_str(&read_until_with_dsr(session, sentinel, PHASE_CAP));
    assert!(
        transcript.contains("Assigned by wacli"),
        "assigned work must never be silent; captured:\n{transcript}"
    );
    assert!(
        transcript.contains("count the crates"),
        "the announcement must say what was assigned; captured:\n{transcript}"
    );

    // The answer goes back, and it is the reply the turn produced.
    daemon.wait_for("the result", PHASE_CAP, |state| !state.results.is_empty());
    let (id, status, summary) = daemon.snapshot(|state| state.results[0].clone());
    assert_eq!(id, "assign-1");
    assert_eq!(status, "completed");
    assert!(
        summary.contains(sentinel),
        "the reported summary must be the reply this chat produced, got: {summary}"
    );

    // Acknowledgement rides the *next* pull, never the one that delivered it:
    // a client that acknowledged on receipt and then died would destroy the work.
    daemon.wait_for("the acknowledging pull", PHASE_CAP, |state| {
        state.pull_acks.iter().any(|ack| ack.contains(&"assign-1".to_string()))
    });
    let acks = daemon.snapshot(|state| state.pull_acks.clone());
    assert!(acks.len() >= 2, "expected at least two pulls, saw: {acks:?}");
    assert!(
        acks[0].is_empty(),
        "the first pull cannot acknowledge work it has not received yet: {acks:?}"
    );
    assert!(
        acks.iter().any(|ack| ack.contains(&"assign-1".to_string())),
        "the assignment must be acknowledged by a later pull: {acks:?}"
    );

    // Exiting withdraws the session: nothing on the daemon reaps it on a clock.
    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
    daemon.wait_for("deregistration", PHASE_CAP, |state| state.deregistered);
}

/// A chat that no daemon will accept still starts, and says why it cannot be
/// assigned work rather than failing or going quiet about it.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_starts_normally_when_it_cannot_enrol_with_a_daemon() {
    let sentinel = "STILL_WORKS_SENTINEL";
    // A port nothing is listening on: enrolment cannot succeed.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = closed.local_addr().expect("addr").port();
    drop(closed);

    let guard = new_harness_guard().expect("harness");
    write_daemon_config(&guard, &format!("http://127.0.0.1:{port}"));
    let mut sg = spawn_chat_in(&guard, &[], &[("OPENPRX_MOCK_RESPONSE", sentinel)]);
    let session = sg.session();
    let mut transcript = read_until_with_dsr(session, "mock/mock", PHASE_CAP);

    // The chat is fully usable: a failed enrolment costs one capability.
    session.send("hello\r").expect("send prompt");
    transcript.push_str(&read_until_with_dsr(session, sentinel, PHASE_CAP));
    assert!(
        transcript.contains("cannot be assigned work"),
        "a failed enrolment must be stated, not swallowed; captured:\n{transcript}"
    );

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

/// A daemon restart must not cost the operator a chat restart.
///
/// The daemon keeps its chat-session registry in memory, so every upgrade,
/// config change or crash recovery leaves a live `prx chat` holding a session
/// id nothing answers to. Before this, the chat said so once and then stayed
/// unassignable until somebody restarted it by hand — which, since daemon
/// restarts are routine, meant assignment quietly stopped working most of the
/// time. Here the restart happens under a chat that nobody touches, and the
/// chat has to come back on its own and run work handed to the *new*
/// registration.
#[test]
#[serial(prx_chat_pty)]
fn test_chat_re_enrols_by_itself_after_the_daemon_forgets_its_session() {
    let sentinel = "RECONNECTED_REPLY_SENTINEL";
    let daemon = FakeDaemon::start_idle();
    let guard = new_harness_guard().expect("harness");
    write_daemon_config(&guard, &daemon.base_url);
    let mut sg = spawn_chat_in(&guard, &[], &[("OPENPRX_MOCK_RESPONSE", sentinel)]);
    let session = sg.session();
    let mut transcript = read_until_with_dsr(session, "mock/mock", PHASE_CAP);

    daemon.wait_for("the first registration", PHASE_CAP, |state| state.registrations == 1);
    // Wait until this chat is actually polling, so the restart lands on a
    // session the daemon really had rather than on one still being set up.
    daemon.wait_for("the first pull", PHASE_CAP, |state| !state.pull_acks.is_empty());

    // The daemon restarts, and has work waiting for whoever registers next.
    // Nobody touches the chat from here on.
    daemon.restart_holding("assign-after-restart", "count the crates");

    daemon.wait_for("the chat to register again", PHASE_CAP, |state| {
        state.registrations == 2
    });

    // Being registered again is not the claim; being able to take work is.
    transcript.push_str(&read_until_with_dsr(session, sentinel, PHASE_CAP));
    assert!(
        transcript.contains("registered again"),
        "a chat that re-enrolled must say so; captured:\n{transcript}"
    );
    assert!(
        transcript.contains("count the crates"),
        "the assignment handed to the new registration must arrive; captured:\n{transcript}"
    );
    daemon.wait_for("the result", PHASE_CAP, |state| !state.results.is_empty());
    let (id, status, summary) = daemon.snapshot(|state| state.results[0].clone());
    assert_eq!(id, "assign-after-restart");
    assert_eq!(status, "completed");
    assert!(
        summary.contains(sentinel),
        "the reply must come from the turn this chat ran, got: {summary}"
    );

    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}
