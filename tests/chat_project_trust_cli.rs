//! End-to-end CLI and PTY integration tests for external project discovery,
//! trust confirmation (`Trust`, `Read-only`, `Reject`), non-interactive safety
//! stop, `prx project` subcommands, and `/project` live switching.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::print_stderr,
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

#[path = "support/loopback_openai.rs"]
mod loopback_openai;
#[path = "support/plain_chat.rs"]
mod plain_chat;

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use expectrl::session::Session;
use loopback_openai::{LoopbackOpenAi, Script, Scripted, write_config};
use plain_chat::{Output, Running, Sandbox};
use serial_test::serial;

const MODEL: &str = "prx-trust-e2e-model";

fn serve(sandbox: &Sandbox, script: Script) -> LoopbackOpenAi {
    let server = LoopbackOpenAi::start(MODEL, Some((5, 3)), script);
    write_config(&sandbox.config_dir, &server.provider(), MODEL, |config| {
        config.workspace_dir.clone_from(&sandbox.workspace);
        config.autonomy.level = openprx::security::AutonomyLevel::Full;
        config.memory.auto_save = false;
    });
    server
}

fn run_in_dir(sandbox: &Sandbox, cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = sandbox.command(args);
    cmd.current_dir(cwd);
    Running::spawn(cmd).wait()
}

fn read_pty_until(session: &mut Session, needle: &str, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut captured = Vec::<u8>::new();
    let mut chunk = [0_u8; 4096];
    while Instant::now() < deadline {
        match session.try_read(&mut chunk) {
            Ok(0) => std::thread::sleep(Duration::from_millis(15)),
            Ok(n) => {
                let slice = &chunk[..n];
                if slice.windows(4).any(|w| w == b"\x1b[6n") {
                    let _ = session.write_all(b"\x1b[1;1R");
                    let _ = session.flush();
                }
                captured.extend_from_slice(slice);
                let text = String::from_utf8_lossy(&captured);
                if text.contains(needle) {
                    return text.into_owned();
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => break,
        }
    }
    panic!(
        "timed out waiting for PTY needle `{needle}`; captured so far:\n{}",
        String::from_utf8_lossy(&captured)
    );
}

fn wait_pty_exit(session: &mut Session, timeout: Duration) -> expectrl::WaitStatus {
    let deadline = Instant::now() + timeout;
    let mut sink = [0_u8; 4096];
    while Instant::now() < deadline {
        let _ = session.try_read(&mut sink);
        if let Ok(status) = session.get_process().status()
            && !matches!(status, expectrl::WaitStatus::StillAlive)
        {
            return status;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = session.get_process_mut().exit(true);
    panic!("timed out waiting for PTY child exit");
}

#[test]
#[serial]
fn pty_external_git_subdir_reject_readonly_trust_and_restart_reuse() {
    let sandbox = Sandbox::new();
    let provider_hits = Arc::new(AtomicUsize::new(0));
    let hits_for_server = Arc::clone(&provider_hits);
    let last_system_prompt = Arc::new(std::sync::Mutex::new(String::new()));
    let prompt_for_server = Arc::clone(&last_system_prompt);

    let _server = serve(
        &sandbox,
        Box::new(move |_idx, request| {
            hits_for_server.fetch_add(1, Ordering::SeqCst);
            if let Some(sys) = request["messages"]
                .as_array()
                .and_then(|msgs| msgs.iter().find(|m| m["role"] == "system"))
                .and_then(|m| m["content"].as_str())
            {
                *prompt_for_server.lock().unwrap() = sys.to_string();
            }
            Scripted::text("TRUST-E2E-OK")
        }),
    );

    let repo = sandbox.root().join("ext-repo-alpha");
    let sub = repo.join("services/worker");
    fs::create_dir_all(repo.join(".git")).expect("test: repo .git");
    fs::create_dir_all(&sub).expect("test: repo subdir");
    fs::write(repo.join("AGENTS.md"), "ALPHA_EXTERNAL_AGENTS_SENTINEL").expect("test: repo AGENTS.md");
    let canon_repo = repo.canonicalize().expect("test: canon repo");
    let projects_json = sandbox.workspace.join("state/projects.json");

    // 1. Choice [3] Reject & exit from Git subdirectory -> exit code 0, zero writes, zero provider calls.
    {
        let mut cmd = sandbox.command(&["chat", "--plain"]);
        cmd.current_dir(&sub);
        let mut session = Session::spawn(cmd).expect("test: spawn PTY reject");
        let _ = session.get_process_mut().set_window_size(120, 40);

        let prompt = read_pty_until(&mut session, "Select [1/2/3]:", Duration::from_secs(20));
        assert!(prompt.contains("ext-repo-alpha"), "{prompt}");
        assert!(prompt.contains(&canon_repo.display().to_string()), "{prompt}");
        assert!(prompt.contains("Detected from:"), "{prompt}");
        assert!(
            prompt.contains("[1]") && prompt.contains("[2]") && prompt.contains("[3]"),
            "{prompt}"
        );

        session.send("3\r").expect("test: send 3");
        let status = wait_pty_exit(&mut session, Duration::from_secs(15));
        assert_eq!(status, expectrl::WaitStatus::Exited(session.get_process().pid(), 0));
        assert!(
            !projects_json.exists(),
            "reject choice must write nothing to projects.json"
        );
        assert!(!repo.join(".git/prx-project-id").exists());
        assert_eq!(provider_hits.load(Ordering::SeqCst), 0);
    }

    // 2. Choice [2] Read-only mode -> banner carries [read-only], skips AGENTS.md, writes zero registry/marker/session files.
    {
        let mut cmd = sandbox.command(&["chat", "--plain"]);
        cmd.current_dir(&sub);
        let mut session = Session::spawn(cmd).expect("test: spawn PTY read-only");
        let _ = session.get_process_mut().set_window_size(120, 40);

        let _ = read_pty_until(&mut session, "Select [1/2/3]:", Duration::from_secs(20));
        session.send("2\r").expect("test: send 2 (read-only)");

        let banner = read_pty_until(&mut session, "[read-only]", Duration::from_secs(20));
        assert!(banner.contains("ext-repo-alpha"), "{banner}");

        session.send("Hello in read-only mode\r").expect("test: send message");
        let _ = read_pty_until(&mut session, "TRUST-E2E-OK", Duration::from_secs(20));
        assert!(
            !last_system_prompt
                .lock()
                .unwrap()
                .contains("ALPHA_EXTERNAL_AGENTS_SENTINEL"),
            "read-only mode must not load external AGENTS.md into provider system prompt"
        );

        session.send("/project status\r").expect("test: send /project status");
        let status_out = read_pty_until(&mut session, "Trust status: read-only", Duration::from_secs(15));
        assert!(status_out.contains("ext-repo-alpha"), "{status_out}");

        session.send("/exit\r").expect("test: send /exit");
        let exit_status = wait_pty_exit(&mut session, Duration::from_secs(15));
        assert_eq!(
            exit_status,
            expectrl::WaitStatus::Exited(session.get_process().pid(), 0)
        );

        assert!(
            !projects_json.exists(),
            "read-only mode must not write state/projects.json"
        );
        assert!(
            !repo.join(".git/prx-project-id").exists(),
            "read-only mode must not write git marker"
        );
        let listed = run_in_dir(&sandbox, &sandbox.workspace, &["chat", "--list-sessions"]);
        assert!(
            listed.stdout.contains("No saved sessions."),
            "read-only mode must not persist chat sessions: {}",
            listed.stdout
        );
    }

    // 3. Choice [1] Trust project -> persists decision, loads AGENTS.md, enters [trusted], and next launch skips prompt!
    {
        let mut cmd = sandbox.command(&["chat", "--plain"]);
        cmd.current_dir(&sub);
        let mut session = Session::spawn(cmd).expect("test: spawn PTY trust");
        let _ = session.get_process_mut().set_window_size(120, 40);

        let _ = read_pty_until(&mut session, "Select [1/2/3]:", Duration::from_secs(20));
        session.send("1\r").expect("test: send 1 (trust)");

        let banner = read_pty_until(&mut session, "[trusted]", Duration::from_secs(20));
        assert!(banner.contains("ext-repo-alpha"), "{banner}");
        assert!(
            projects_json.exists(),
            "confirming trust must persist state/projects.json"
        );

        session
            .send("Hello in trusted mode\r")
            .expect("test: send trusted message");
        let _ = read_pty_until(&mut session, "TRUST-E2E-OK", Duration::from_secs(20));
        assert!(
            last_system_prompt
                .lock()
                .unwrap()
                .contains("ALPHA_EXTERNAL_AGENTS_SENTINEL"),
            "trusted mode must load project AGENTS.md"
        );

        session.send("/exit\r").expect("test: send /exit");
        let exit_status = wait_pty_exit(&mut session, Duration::from_secs(15));
        assert_eq!(
            exit_status,
            expectrl::WaitStatus::Exited(session.get_process().pid(), 0)
        );
    }

    // 4. Restart in already-trusted project -> enters [trusted] directly with zero prompt!
    {
        let mut cmd = sandbox.command(&["chat", "--plain"]);
        cmd.current_dir(&repo);
        let mut session = Session::spawn(cmd).expect("test: spawn PTY restart");
        let _ = session.get_process_mut().set_window_size(120, 40);

        let banner = read_pty_until(&mut session, "[trusted]", Duration::from_secs(20));
        assert!(
            !banner.contains("Select [1/2/3]:"),
            "already-trusted project restart must not re-prompt: {banner}"
        );
        session.send("/exit\r").expect("test: send /exit");
        let exit_status = wait_pty_exit(&mut session, Duration::from_secs(15));
        assert_eq!(
            exit_status,
            expectrl::WaitStatus::Exited(session.get_process().pid(), 0)
        );
    }
}

#[test]
fn cli_project_status_list_revoke_move_and_live_project_switch() {
    let sandbox = Sandbox::new();
    let provider_hits = Arc::new(AtomicUsize::new(0));
    let hits_for_server = Arc::clone(&provider_hits);

    let _server = serve(
        &sandbox,
        Box::new(move |_idx, _req| {
            hits_for_server.fetch_add(1, Ordering::SeqCst);
            Scripted::text("SWITCH-TURN-OK")
        }),
    );

    let proj_a = sandbox.root().join("cli-proj-a");
    let proj_b = sandbox.root().join("cli-proj-b");
    fs::create_dir_all(&proj_a).expect("test: proj_a");
    fs::create_dir_all(proj_b.join(".git")).expect("test: proj_b .git");
    let canon_a = proj_a.canonicalize().expect("test: canon_a");
    let canon_b = proj_b.canonicalize().expect("test: canon_b");

    // Personal workspace status JSON when running inside `sandbox.home` (unanchored $HOME).
    let home_status = run_in_dir(&sandbox, &sandbox.home, &["project", "status", "--json"]);
    assert!(home_status.status.success(), "stderr: {}", home_status.stderr);
    let home_json: serde_json::Value = serde_json::from_str(&home_status.stdout).expect("test: home status json");
    assert_eq!(home_json["scope"], "personal");
    assert_eq!(home_json["trust_status"], "personal");

    // Non-interactive `prx chat --message` from external cwd refuses before hitting provider.
    let refused = run_in_dir(&sandbox, &proj_a, &["chat", "--message", "hello"]);
    assert!(!refused.status.success());
    assert!(refused.stderr.contains("cli-proj-a"), "stderr: {}", refused.stderr);
    assert_eq!(provider_hits.load(Ordering::SeqCst), 0);

    // Explicitly trust Project A and Project B via `prx project trust`.
    let trust_a = run_in_dir(
        &sandbox,
        &sandbox.workspace,
        &["project", "trust", canon_a.to_str().unwrap()],
    );
    assert!(trust_a.status.success(), "stderr: {}", trust_a.stderr);
    let trust_b = run_in_dir(
        &sandbox,
        &sandbox.workspace,
        &["project", "trust", canon_b.to_str().unwrap()],
    );
    assert!(trust_b.status.success(), "stderr: {}", trust_b.stderr);

    // Inspect `prx project list --json` (personal + 2 trusted external projects).
    let list_out = run_in_dir(&sandbox, &sandbox.workspace, &["project", "list", "--json"]);
    assert!(list_out.status.success());
    let list_json: Vec<serde_json::Value> = serde_json::from_str(&list_out.stdout).expect("test: list json");
    assert_eq!(list_json.len(), 3);
    assert_eq!(list_json[0]["scope"], "personal");
    assert!(
        list_json
            .iter()
            .filter(|row| row["scope"] == "external")
            .all(|row| row["trust_status"] == "trusted")
    );

    // Revoke Project B via `prx project revoke` and verify live `/project switch` in `prx chat --plain`
    // switches cleanly into trusted Project A, refuses revoked Project B, and switches back to `personal`!
    let revoke_b = run_in_dir(
        &sandbox,
        &sandbox.workspace,
        &["project", "revoke", canon_b.to_str().unwrap()],
    );
    assert!(revoke_b.status.success(), "stderr: {}", revoke_b.stderr);

    let mut repl = Running::spawn(sandbox.command(&["chat", "--plain"]));
    repl.send(&format!("/project switch {}", canon_a.display()));
    repl.send("/project list");
    repl.send(&format!("/project switch {}", canon_b.display()));
    repl.send("/project switch personal");
    repl.send("/project status");
    repl.send("/exit");
    let repl_out = repl.wait();
    assert!(repl_out.status.success(), "stderr: {}", repl_out.stderr);
    assert!(
        repl_out.stdout.contains("Switched to project cli-proj-a"),
        "stdout:\n{}",
        repl_out.stdout
    );
    assert!(
        repl_out
            .stdout
            .contains("Cannot switch into untrusted project 'cli-proj-b'")
            && repl_out.stdout.contains("[revoked]"),
        "stdout:\n{}",
        repl_out.stdout
    );
    assert!(
        repl_out.stdout.contains("Switched to Personal workspace"),
        "stdout:\n{}",
        repl_out.stdout
    );

    // Move trusted Project A to a new path -> `prx project status --json` reports `path-changed`
    // and non-interactive `prx chat --message` refuses until re-confirmed!
    let proj_a_moved = sandbox.root().join("cli-proj-a-moved");
    fs::rename(&proj_a, &proj_a_moved).expect("test: move proj_a");
    let moved_status = run_in_dir(&sandbox, &proj_a_moved, &["project", "status", "--json"]);
    assert!(moved_status.status.success());
    let moved_json: serde_json::Value = serde_json::from_str(&moved_status.stdout).expect("test: moved status json");
    assert_eq!(moved_json["trust_status"], "path-changed");

    let hits_before_moved = provider_hits.load(Ordering::SeqCst);
    let moved_refused = run_in_dir(&sandbox, &proj_a_moved, &["chat", "--message", "hello after move"]);
    assert!(
        !moved_refused.status.success(),
        "moved project must require re-confirmation before running turns"
    );
    assert_eq!(provider_hits.load(Ordering::SeqCst), hits_before_moved);
}
