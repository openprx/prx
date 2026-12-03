//! Fullscreen chat compaction over a loopback OpenAI-compatible provider (real
//! HTTP/SSE) with a real SQLite transcript (CF-R5, CF-R12).
//!
//! Tool-heavy turns push the history past a small window and the in-turn
//! `switch` preflight writes a durable handoff; an explicit `/compact` below
//! the threshold does the same. The next request carries the handoff and the
//! lookup tool, and the scripted lookup returns the planted fact from the real
//! transcript. The start banner and `/sessions` name the chat session.

use super::guarded_delivery::screen_text;
use std::time::{Duration, Instant};

use super::{
    HarnessGuard, MULTI_STAGE_BUDGET, PHASE_CAP, SessionGuard, TestDeadline, TrackedSession, ack_all_dsr_with_pending,
    build_provider_chat_command_in, drain_with_dsr, new_harness_guard, prepare_owned_chat_fixture,
    read_until_all_with_dsr, read_until_with_dsr, spawn_chat_command, wait_for_graceful_exit,
};
use crate::compaction_script::{
    PLANT, RECALL, RECALL_WINDOW_TOKENS, RECALLED, assert_handoff_chain, assistant_reply_count,
    carries_handoff_and_lookup, chat_session_id, lookup_results, over_hard_limit_after_handoff, planted_row_content,
    read_done, read_line, session_handoffs, stored_handoffs, switch_event_counts, write_filler_files,
};
use crate::loopback_openai::LoopbackOpenAi;

const MODEL: &str = "prx-loop-model";
/// A window the manual case never crosses.
const LARGE_WINDOW_TOKENS: usize = 200_000;
/// Response reserve in both cases.
const RESERVE_TOKENS: usize = 256;
/// Messages kept verbatim after compaction.
const KEEP_RECENT: usize = 2;
/// Scripted usage of every completion (`prompt`, `completion`).
const USAGE: (u64, u64) = (11, 7);
/// Filler files of the switch case; the automatic switch comes well before
/// the last one.
const SWITCH_FILLERS: usize = 10;

/// The workspace the chat runs in: `OPENPRX_WORKSPACE` of the harness, which
/// wins over `<config dir>/workspace` (b004c7ac0).
fn workspace(guard: &HarnessGuard) -> std::path::PathBuf {
    guard.workspace_dir.clone()
}

fn start(guard: &HarnessGuard, window: usize, filler_files: usize) -> (LoopbackOpenAi, SessionGuard) {
    let server = LoopbackOpenAi::start(MODEL, Some(USAGE), crate::compaction_script::script());
    let provider = server.provider();
    crate::loopback_openai::write_config(&guard.config_dir, &provider, MODEL, |config| {
        config.workspace_dir = workspace(guard);
        config.autonomy.level = openprx::security::AutonomyLevel::Full;
        config.agent.compaction.mode = openprx::config::schema::AgentCompactionMode::Switch;
        config.agent.compaction.max_context_tokens = window;
        config.agent.compaction.reserve_tokens = RESERVE_TOKENS;
        config.agent.compaction.keep_recent_messages = KEEP_RECENT;
        // Context comes from the session and its handoff alone: a saved
        // long-term memory of the planted line is recalled by its own,
        // separate path and would put the fact back outside the handoff.
        config.memory.auto_save = false;
    });
    prepare_owned_chat_fixture(guard, &provider, MODEL);
    std::fs::create_dir_all(workspace(guard)).expect("test: workspace");
    write_filler_files(&workspace(guard), filler_files);
    // One aggregate budget for every session of this scenario (see MULTI_STAGE_BUDGET).
    let deadline = TestDeadline::new(MULTI_STAGE_BUDGET);
    (server, respawn(guard, &provider, &[], deadline))
}

/// Start the fullscreen chat against an already configured fixture, sharing `deadline`.
fn respawn(guard: &HarnessGuard, provider: &str, args: &[&str], deadline: TestDeadline) -> SessionGuard {
    let command = build_provider_chat_command_in(guard, provider, MODEL, args, &[("PRX_TUI", "1")]);
    SessionGuard::with_deadline(spawn_chat_command(command), deadline)
}

/// Drain interval while a turn runs.
const DRAIN_SLICE: Duration = Duration::from_millis(100);

/// Send `line` and wait until the real store holds `replies` assistant
/// replies, draining the PTY meanwhile. The fullscreen renderer redraws only
/// changed cells, so a reply sharing a prefix with an earlier one is not a
/// reliable PTY needle; the durable reply is.
fn turn(guard: &HarnessGuard, session: &mut SessionGuard, line: &str, replies: usize) {
    let session = session.session();
    session.enter_phase(&format!("turn: reply {replies}"));
    session.send(format!("{line}\r")).expect("send turn");
    let started = Instant::now();
    let limit = PHASE_CAP.min(session.deadline.remaining());
    while assistant_reply_count(&workspace(guard)) < replies {
        assert!(
            started.elapsed() < limit,
            "reply {replies} to `{line}` timed out in phase `{}`",
            session.phase
        );
        drain_with_dsr(session, DRAIN_SLICE);
    }
}

/// The newest persisted assistant reply.
fn last_reply(guard: &HarnessGuard) -> String {
    crate::loopback_openai::assistant_messages(&workspace(guard))
        .pop()
        .unwrap_or_default()
}

/// The id `· session chat-<32 letters>` names in `screen` once all whitespace
/// is removed, so a banner the terminal wrapped onto several rows (a long
/// workspace path in its `owner=` field) still reads as one line.
fn banner_session_id(screen: &str) -> Option<String> {
    const MARKER: &str = "\u{00B7}session";
    let compact: String = screen.split_whitespace().collect();
    let start = compact.find(MARKER)? + MARKER.len();
    let id: String = compact.get(start..)?.chars().take("chat-".len() + 32).collect();
    let letters = id.strip_prefix("chat-")?;
    (letters.len() == 32 && letters.chars().all(|c| c.is_ascii_lowercase())).then_some(id)
}

/// Wait until the start banner on the screen names the chat session, however
/// the terminal wrapped it, and return that id.
fn wait_for_start_banner(session: &mut TrackedSession) -> String {
    session.enter_phase("wait[start banner session id]");
    let limit = PHASE_CAP.min(session.deadline.remaining());
    let started = Instant::now();
    let mut buf = [0u8; 4096];
    let mut pending = String::new();
    loop {
        if let Some(id) = banner_session_id(&session.screen.contents()) {
            return id;
        }
        assert!(
            started.elapsed() < limit,
            "the start banner never named the session. Screen:\n{}",
            session.screen.contents()
        );
        match session.try_read(&mut buf) {
            Ok(0) => panic!(
                "PTY hit EOF before the start banner. Screen:\n{}",
                session.screen.contents()
            ),
            Ok(n) => {
                session.record(&buf[..n]);
                ack_all_dsr_with_pending(session, &buf[..n], &mut pending);
            }
            // The poll interval of the harness's own PTY waits.
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("PTY read error before the start banner: {error}"),
        }
    }
}

/// Wait until the `/compact` sent right before this call has been submitted and
/// produced fresh output naming `"window"` (either `"Compacted ..."` or
/// `"Nothing to compact ..."`), never matching stale screen text from an
/// earlier turn or returning while `/compact` is still in the input box.
fn wait_for_fresh_compact_report(session: &mut TrackedSession, before_screen: &str, cap: Duration) {
    session.enter_phase("wait[fresh compact report]");
    let limit = cap.min(session.deadline.remaining());
    let started = Instant::now();
    let mut accum = Vec::new();
    let mut buf = [0u8; 4096];
    let mut pending = String::new();
    loop {
        let view = String::from_utf8_lossy(&accum);
        let visible = session.screen.contents();
        let input_cleared = !visible.contains("› /compact");
        let fresh_match = view.contains("Nothing to compact")
            || view.contains("Compacted")
            || (input_cleared && view.contains("window"));
        let screen_updated_match =
            input_cleared && visible != before_screen && visible.contains("window") && started.elapsed() >= DRAIN_SLICE;
        if fresh_match || screen_updated_match {
            return;
        }
        assert!(
            started.elapsed() < limit,
            "timed out waiting for fresh /compact report. Captured:\n{view}\nScreen:\n{visible}"
        );
        match session.try_read(&mut buf) {
            Ok(0) => panic!("PTY hit EOF waiting for fresh /compact report. Screen:\n{visible}"),
            Ok(n) => {
                accum.extend_from_slice(&buf[..n]);
                session.record(&buf[..n]);
                ack_all_dsr_with_pending(session, &buf[..n], &mut pending);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => panic!("PTY read error waiting for fresh /compact report: {error}"),
        }
    }
}

fn exit(session: &mut SessionGuard) {
    let session = session.session();
    session.send("/exit\r").expect("send /exit");
    wait_for_graceful_exit(session);
}

fn assert_handoff_and_recall(guard: &HarnessGuard, server: &LoopbackOpenAi) {
    let (handoffs, unavailable) = switch_event_counts(&workspace(guard));
    assert!(handoffs >= 1, "a context-switch handoff event is stored");
    assert_eq!(unavailable, 0, "no handoff_unavailable degradation is stored");
    assert!(
        server.requests().iter().any(carries_handoff_and_lookup),
        "a later request carries the handoff and transcript_history_lookup"
    );
}

#[test]
#[serial_test::serial(prx_chat_pty)]
fn switch_compaction_and_recall() {
    let guard = new_harness_guard().expect("isolated chat paths");
    let (server, mut session) = start(&guard, RECALL_WINDOW_TOKENS, SWITCH_FILLERS);
    let deadline = session.session().deadline;
    let banner_id = wait_for_start_banner(session.session());
    turn(&guard, &mut session, PLANT, 1);
    turn(&guard, &mut session, &read_line(0), 2);
    assert_eq!(last_reply(&guard), read_done(0), "tool turn 0 completed");
    session.session().send("/compact\r").expect("send /compact");
    let compacted = screen_text(&read_until_with_dsr(session.session(), "Compacted", PHASE_CAP));
    assert!(!compacted.contains("lossy"), "manual compaction compacted: {compacted}");
    let mut replies = 2;
    let mut next_file = 1;
    while stored_handoffs(&workspace(&guard)).len() < 2 && next_file < SWITCH_FILLERS {
        replies += 1;
        turn(&guard, &mut session, &read_line(next_file), replies);
        assert_eq!(
            last_reply(&guard),
            read_done(next_file),
            "tool turn {next_file} completed"
        );
        next_file += 1;
    }
    let id = chat_session_id(&workspace(&guard));
    // Right after the automatic switch: both read the compacted state.
    // Drain any buffered bytes before sending `/compact` so an earlier screen
    // containing `"window"` cannot satisfy the wait before `/compact` runs and
    // merge `/branch 1` into the same paste burst.
    drain_with_dsr(session.session(), DRAIN_SLICE);
    let before_compact_screen = session.session().screen.contents();
    session.session().send("/compact\r").expect("send /compact");
    wait_for_fresh_compact_report(session.session(), &before_compact_screen, PHASE_CAP);
    drain_with_dsr(session.session(), Duration::from_millis(150));
    session.session().send("/branch 1\r").expect("send /branch");
    let branched = screen_text(&read_until_with_dsr(session.session(), "Created branch", PHASE_CAP));
    replies += 1;
    turn(&guard, &mut session, RECALL, replies);
    assert_eq!(last_reply(&guard), RECALLED, "the branch recalls the planted fact");
    session.session().send("/sessions\r").expect("send /sessions");
    let sessions = read_until_with_dsr(session.session(), "current chat session", PHASE_CAP);
    exit(&mut session);
    drop(session);

    let mut resumed = respawn(&guard, &server.provider(), &["--session", &id], deadline);
    read_until_with_dsr(resumed.session(), MODEL, PHASE_CAP);
    replies += 1;
    turn(&guard, &mut resumed, RECALL, replies);
    assert_eq!(
        last_reply(&guard),
        RECALLED,
        "the restarted session recalls the planted fact"
    );
    exit(&mut resumed);
    drop(resumed);

    assert_handoff_and_recall(&guard, &server);
    assert_handoff_chain(&session_handoffs(&workspace(&guard), &id), 2);
    assert!(!branched.contains("Branch aborted"), "/branch succeeded: {branched}");
    let has_branch_handoff = stored_handoffs(&workspace(&guard))
        .iter()
        .any(|handoff| !handoff.session_key.ends_with(&id));
    assert!(
        has_branch_handoff,
        "/branch 1 kept the handoff turn of the compacted state"
    );
    let row = planted_row_content(&workspace(&guard));
    let results = lookup_results(&server.requests());
    assert!(
        !results.is_empty() && results.iter().all(|result| result.contains(&row)),
        "every lookup result carries the stored row `{row}`: {results:?}"
    );
    assert!(
        !over_hard_limit_after_handoff(&workspace(&guard)),
        "the window fits handoff, tail and tool schemas"
    );
    assert_eq!(banner_id, id, "the start banner shows the session id `{id}`");
    assert!(
        screen_text(&sessions).contains("current chat session"),
        "/sessions names the current chat session first"
    );
}

/// `/cost` right after a reply reports that turn's exact scripted usage
/// (the final usage lands in the turn's acknowledged commit).
#[test]
#[serial_test::serial(prx_chat_pty)]
fn cost_right_after_a_reply_reports_that_turns_exact_usage() {
    let guard = new_harness_guard().expect("isolated chat paths");
    let (_server, mut session) = start(&guard, LARGE_WINDOW_TOKENS, 0);
    read_until_with_dsr(session.session(), MODEL, PHASE_CAP);
    turn(&guard, &mut session, PLANT, 1);
    session.session().send("/cost\r").expect("send /cost");
    let report = screen_text(&read_until_all_with_dsr(
        session.session(),
        &["Session cost", "Completion tokens", "Total tokens"],
        PHASE_CAP,
    ));
    exit(&mut session);
    drop(session);

    let report = report.split_whitespace().collect::<Vec<_>>().join(" ");
    for line in [
        "Metered turns: 1".to_owned(),
        format!("Prompt tokens: {} (incl. cache)", USAGE.0),
        format!("Completion tokens: {}", USAGE.1),
        format!("Total tokens: {}", USAGE.0 + USAGE.1),
    ] {
        assert!(report.contains(&line), "/cost reports `{line}`: {report}");
    }
}

#[test]
#[serial_test::serial(prx_chat_pty)]
fn manual_compact_below_threshold() {
    let guard = new_harness_guard().expect("isolated chat paths");
    let (server, mut session) = start(&guard, LARGE_WINDOW_TOKENS, 2);
    read_until_with_dsr(session.session(), MODEL, PHASE_CAP);
    turn(&guard, &mut session, PLANT, 1);
    turn(&guard, &mut session, &read_line(0), 2);
    turn(&guard, &mut session, &read_line(1), 3);
    session.session().send("/compact\r").expect("send /compact");
    let compacted = screen_text(&read_until_with_dsr(session.session(), "Compacted", PHASE_CAP));
    assert!(
        !compacted.contains("Nothing to compact") && !compacted.contains("lossy"),
        "manual compaction compacted: {compacted}"
    );
    turn(&guard, &mut session, RECALL, 4);
    assert_eq!(last_reply(&guard), RECALLED, "the lookup returned the planted fact");
    exit(&mut session);
    drop(session);

    assert_handoff_and_recall(&guard, &server);
}
