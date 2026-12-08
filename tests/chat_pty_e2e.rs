//! PTY-driven end-to-end tests for `prx chat`.
//!
//! These tests spawn the real `prx` binary inside a pseudo-terminal and assert
//! on the observable stdout/stderr stream. They cover regressions that pure
//! unit tests cannot catch (banner ordering, slash-command dispatch under TUI,
//! double-Ctrl-C semantics, ANSI escape elision under `--plain`).
//!
//! ## How it works
//!
//! - `test-mock` feature is required at build time (CI must pass
//!   `--features test-mock`). It adds the `mock` provider to the factory and
//!   to `list_providers()` so the availability check accepts it without an
//!   API key.
//! - Each test allocates a fresh `tempfile::TempDir` and points
//!   `OPENPRX_CONFIG_DIR` / `OPENPRX_WORKSPACE` / `HOME` / `XDG_DATA_HOME`
//!   into it, so the suite is fully hermetic — no `~/.openprx/` writes, no
//!   reedline history pollution.
//! - `PRX_TUI=0` forces the legacy reedline + `BufRead` fallback so the banner
//!   reliably lands on stdout (the ratatui path renders into the alt-screen
//!   and cannot be scraped by line-oriented matchers).
//! - reedline (and crossterm under the hood) probes cursor position via the
//!   DSR escape sequence `ESC [ 6 n` and blocks waiting for a `ESC [ <r> ;
//!   <c> R` reply that only a real terminal emulator generates. The
//!   `read_until_with_dsr` helper below scans the PTY stream and writes a
//!   synthetic `\x1b[1;1R` reply every time it sees a query, so the chat
//!   loop unblocks under expectrl.
//! - `serial_test::serial` keeps PTY tests from racing for controlling-tty
//!   resources without forcing `--test-threads=1` globally.
//!
//! ## Failure handling
//!
//! When the host has no usable PTY (rare on Linux but possible in some
//! containers), `expectrl::spawn` returns an `Err`. We treat that as a real
//! test failure (`panic!`) rather than silently passing — a silent skip
//! would mask "the test never actually ran" as "the test passed". Mark
//! these tests `#[ignore]` instead if you want to opt out per-environment.

#![cfg(feature = "test-mock")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::doc_markdown,
    clippy::missing_const_for_fn,
    clippy::match_same_arms,
    // The fake daemon below shares its recorded state between the test thread
    // and the thread serving HTTP. `parking_lot` is a library dependency and is
    // not reachable from an integration test, and the project's ban on
    // `std::sync::Mutex` exempts test code for exactly this reason: there is no
    // production path here to poison.
    clippy::disallowed_types,
    clippy::disallowed_methods
)]

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use expectrl::session::Session;
use serial_test::serial;
use tempfile::TempDir;

#[path = "chat_pty_e2e/compaction.rs"]
mod compaction;
#[path = "support/compaction_script.rs"]
mod compaction_script;
#[path = "chat_pty_e2e/guarded_delivery.rs"]
mod guarded_delivery;
#[path = "support/loopback_openai.rs"]
mod loopback_openai;
#[path = "support/plain_chat.rs"]
mod plain_chat;
#[path = "chat_pty_e2e/screen.rs"]
mod screen;
#[path = "chat_pty_e2e/search_reachability.rs"]
mod search_reachability;
#[path = "chat_pty_e2e/supervised_file_edit.rs"]
mod supervised_file_edit;

// D-071: every wait below ends on an event (the expected output, the process
// exiting, the peer recording a call). The limits only turn a hang into a
// failure. A wait for output also fails at once when the process has exited.
//
// Budget (REQ-PTY-BANNER-EXIT-FLAKE): nextest kills a test at 60 s, and the kill
// reports only TIMEOUT. Each single-session test therefore shares one deadline
// (TEST_BUDGET); every wait takes min(PHASE_CAP, remaining); a failure names
// its phase and fails before the kill. Multi-stage scenarios share
// MULTI_STAGE_BUDGET across their sessions. Cleanup after a failure is bounded
// by CLEANUP_BUDGET.
const PHASE_CAP: Duration = Duration::from_secs(20);
const TEST_BUDGET: Duration = Duration::from_secs(45);
const MULTI_STAGE_BUDGET: Duration = Duration::from_secs(55);
const CLEANUP_BUDGET: Duration = Duration::from_secs(5);
/// Bound on the output kept for a failure report (reads stop appending past it).
const MAX_CAPTURE_BYTES: usize = 4 * 1024 * 1024;

/// One absolute deadline shared by the waits of a test (or of one scenario).
#[derive(Clone, Copy)]
struct TestDeadline {
    started: Instant,
    budget: Duration,
}

impl TestDeadline {
    fn new(budget: Duration) -> Self {
        Self {
            started: Instant::now(),
            budget,
        }
    }

    /// Time left before the budget ends; saturates at zero.
    fn remaining(&self) -> Duration {
        self.budget.saturating_sub(self.started.elapsed())
    }

    fn elapsed_ms(&self) -> u128 {
        self.started.elapsed().as_millis()
    }
}

/// Synthetic reply to ESC[6n (Device Status Report → Report Cursor Position).
/// Real terminals respond with `ESC [ row ; col R`; we always answer 1;1.
const DSR_REPLY: &[u8] = b"\x1b[1;1R";
/// Query reedline / crossterm emits when probing the cursor.
const DSR_QUERY: &[u8] = b"\x1b[6n";

/// Holds the lifetime of the tempdir alongside the spawned session so any
/// late writes by the chat process land inside the sandbox (and clean up
/// when the test ends).
struct HarnessGuard {
    tempdir: Option<TempDir>,
    config_dir: PathBuf,
    workspace_dir: PathBuf,
    home_dir: PathBuf,
    xdg_data: PathBuf,
    xdg_cache: PathBuf,
    xdg_state: PathBuf,
    xdg_config: PathBuf,
}

/// Locate the test-built `prx` binary. Cargo provides this via
/// `CARGO_BIN_EXE_<bin-name>` during `cargo test`.
fn prx_binary() -> &'static str {
    env!("CARGO_BIN_EXE_prx")
}

/// A chat `-p` override owns a non-root connection. A process child inherits
/// that source and completes instead of claiming the configured root URL/key.
#[test]
#[serial(prx_chat_pty)]
fn chat_provider_override_process_child_keeps_non_root_connection() {
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    let guard = new_harness_guard().expect("isolated chat paths");
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback bind");
    listener.set_nonblocking(true).expect("nonblocking loopback");
    let address = listener.local_addr().expect("loopback address");
    let root_provider = format!("custom:http://{address}/root/v1");
    let override_provider = format!("custom:http://{address}/override/v1");
    let mut config = openprx::config::Config {
        config_path: guard.config_dir.join("config.toml"),
        workspace_dir: guard.workspace_dir.clone(),
        default_provider: Some(root_provider),
        default_model: Some("probe-model".to_string()),
        api_key: Some("PRX-CHAT-ROOT-KEY".to_string()),
        ..openprx::config::Config::default()
    };
    config.sessions_spawn.process_memory_strategy = "isolated_private".to_string();
    config.tool_tiering.always_include.push("sessions_spawn".to_string());
    std::fs::write(
        &config.config_path,
        toml::to_string_pretty(&config).expect("serialize chat config"),
    )
    .expect("write chat config");
    prepare_owned_chat_fixture(&guard, &override_provider, "probe-model");

    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let server_seen = Arc::clone(&seen);
    let server_stop = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        while !server_stop.load(Ordering::Relaxed) {
            let (mut stream, _) = match listener.accept() {
                Ok(accepted) => accepted,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("loopback accept: {error}"),
            };
            stream.set_nonblocking(false).expect("blocking loopback connection");
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .expect("read timeout");
            let mut bytes = Vec::new();
            let mut chunk = [0_u8; 4096];
            let head_end = loop {
                let read = stream.read(&mut chunk).expect("request read");
                if read == 0 {
                    break None;
                }
                bytes.extend_from_slice(&chunk[..read]);
                if let Some(offset) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                    break Some(offset + 4);
                }
            };
            let Some(head_end) = head_end else { continue };
            let head = String::from_utf8_lossy(&bytes[..head_end]).to_string();
            let length = head
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|value| value.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            while bytes.len().saturating_sub(head_end) < length {
                let read = stream.read(&mut chunk).expect("body read");
                if read == 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..read]);
            }
            let body = String::from_utf8_lossy(&bytes[head_end..]).to_string();
            server_seen
                .lock()
                .expect("request sink")
                .push((head.clone(), body.clone()));
            let parent_count = server_seen
                .lock()
                .expect("request sink")
                .iter()
                .filter(|(_, body)| body.contains("PRX_CHAT_PARENT"))
                .count();
            let message = if body.contains("PRX_CHAT_PARENT") && parent_count == 1 {
                serde_json::json!({"role":"assistant","content":null,"tool_calls":[{
                    "id":"call-prx-chat-spawn","type":"function","function":{
                        "name":"sessions_spawn","arguments":serde_json::json!({
                            "action":"spawn_batch","mode":"process","tasks":["PRX_CHAT_CHILD"]
                        }).to_string()
                    }
                }]})
            } else if body.contains("PRX_CHAT_PARENT") && parent_count == 2 {
                let start = body.find("batch-").expect("batch id in parent request");
                let batch_id = &body[start..start + 42];
                serde_json::json!({"role":"assistant","content":null,"tool_calls":[{
                    "id":"call-prx-chat-join","type":"function","function":{
                        "name":"sessions_spawn","arguments":serde_json::json!({"action":"join","batch_id":batch_id}).to_string()
                    }
                }]})
            } else {
                serde_json::json!({"role":"assistant","content":"PRX-CHAT-OVERRIDE-OK"})
            };
            let payload = serde_json::json!({
                "id":"chatcmpl-prx-override","object":"chat.completion","created":1,
                "model":"probe-model","choices":[{"index":0,"message":message,"finish_reason":"stop"}],
                "usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}
            })
            .to_string();
            let (content_type, payload) = if body.contains("\"stream\":true") {
                let (delta, finish_reason) = message.get("tool_calls").map_or_else(
                    || (serde_json::json!({"content":message["content"]}), "stop"),
                    |calls| {
                        let mut calls = calls.as_array().expect("tool calls array").clone();
                        for (index, call) in calls.iter_mut().enumerate() {
                            call["index"] = serde_json::json!(index);
                        }
                        (serde_json::json!({"tool_calls":calls}), "tool_calls")
                    },
                );
                let chunk = serde_json::json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]});
                let finish = serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":finish_reason}]});
                (
                    "text/event-stream",
                    format!("data: {chunk}\n\ndata: {finish}\n\ndata: [DONE]\n\n"),
                )
            } else {
                ("application/json", payload)
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            stream.write_all(response.as_bytes()).expect("loopback reply");
        }
    });

    let mut command = Command::new(prx_binary());
    command
        .current_dir(&guard.workspace_dir)
        .arg("--config-dir")
        .arg(&guard.config_dir)
        .arg("chat")
        .arg("--plain")
        .arg("-p")
        .arg(&override_provider)
        .arg("--model")
        .arg("probe-model")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &guard.home_dir)
        .env("XDG_DATA_HOME", &guard.xdg_data)
        .env("XDG_CACHE_HOME", &guard.xdg_cache)
        .env("XDG_STATE_HOME", &guard.xdg_state)
        .env("XDG_CONFIG_HOME", &guard.xdg_config)
        .env("PRX_TUI", "0")
        .env("NO_COLOR", "1")
        .env("TERM", "xterm-256color")
        .env("RUST_LOG", "off")
        .env("SESSION_WORKER_SECRET", "PRX-CHAT-ISOLATED-SECRET-32BYTES")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("chat binary");
    child
        .stdin
        .take()
        .expect("chat stdin")
        .write_all(b"PRX_CHAT_PARENT\n/exit\n")
        .expect("chat script");
    let output = child.wait_with_output().expect("chat output");
    stop.store(true, Ordering::Relaxed);
    server.join().expect("loopback server");
    assert!(
        output.status.success(),
        "chat stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = seen.lock().expect("request sink");
    let observed_results = requests
        .iter()
        .flat_map(|(_, body)| serde_json::from_str::<serde_json::Value>(body))
        .flat_map(|request| request["messages"].as_array().cloned().unwrap_or_default())
        .filter(|message| message["role"] == "tool")
        .filter_map(|message| message["content"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    let joined = requests.iter().any(|(_, body)| {
        let Ok(request) = serde_json::from_str::<serde_json::Value>(body) else {
            return false;
        };
        request["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|message| message["role"] == "tool")
            .filter_map(|message| message["content"].as_str())
            .filter_map(|content| serde_json::from_str::<serde_json::Value>(content).ok())
            .any(|result| {
                result["total"] == 1
                    && result["completed"].as_array().is_some_and(|items| items.len() == 1)
                    && result["failed"] == serde_json::json!([])
                    && result["killed"] == serde_json::json!([])
                    && result["no_result"] == serde_json::json!([])
            })
    });
    assert!(
        joined,
        "parent did not observe one completed child; parent requests={}, total requests={}, tool results={observed_results:?}, stdout={}, stderr={}",
        requests
            .iter()
            .filter(|(_, body)| body.contains("PRX_CHAT_PARENT"))
            .count(),
        requests.len(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        requests.iter().any(|(_, body)| body.contains("PRX_CHAT_CHILD")),
        "process child never called the override"
    );
    assert!(
        requests
            .iter()
            .all(|(head, _)| head.contains("/override/v1") && !head.contains("PRX-CHAT-ROOT-KEY"))
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("PRX-CHAT-OVERRIDE-OK"));
}

/// Build a fully-isolated `Command` for `prx chat`, redirecting every path the
/// chat session might write to into a fresh tempdir.
///
/// Caller is responsible for keeping the returned `HarnessGuard` alive for
/// the duration of the session (the `TempDir` is dropped together with it).
fn new_harness_guard() -> std::io::Result<HarnessGuard> {
    let tempdir = TempDir::new()?;
    let base = tempdir.path();
    let config_dir = base.join("config");
    let workspace_dir = base.join("workspace");
    let home_dir = base.join("home");
    let xdg_data = base.join("xdg_data");
    let xdg_cache = base.join("xdg_cache");
    let xdg_state = base.join("xdg_state");
    let xdg_config = base.join("xdg_config");
    for dir in [
        &config_dir,
        &workspace_dir,
        &home_dir,
        &xdg_data,
        &xdg_cache,
        &xdg_state,
        &xdg_config,
    ] {
        std::fs::create_dir_all(dir)?;
    }

    Ok(HarnessGuard {
        tempdir: Some(tempdir),
        config_dir,
        workspace_dir,
        home_dir,
        xdg_data,
        xdg_cache,
        xdg_state,
        xdg_config,
    })
}

/// Every owned PTY config supplies zero tariffs and an exact native-tools
/// declaration for its fixture models. Existing configuration values
/// (including daemon and security settings) survive.
fn prepare_owned_chat_fixture(guard: &HarnessGuard, provider: &str, model: &str) {
    let path = guard.config_dir.join("config.toml");
    let mut document = if path.exists() {
        toml::from_str::<toml::Value>(&std::fs::read_to_string(&path).expect("read owned chat config"))
            .expect("parse owned chat config")
    } else {
        // The normal missing-file loader serializes this same default. Its
        // computed workspace/config paths are serde-skipped and stay unchanged.
        toml::Value::try_from(openprx::config::Config::default()).expect("serialize chat defaults")
    };
    let default_cost = toml::Value::try_from(openprx::config::CostConfig::default()).expect("serialize cost defaults");
    let default_prices = default_cost.get("prices").expect("default cost prices").clone();
    let cost = document
        .as_table_mut()
        .expect("chat config table")
        .entry("cost")
        .or_insert(default_cost)
        .as_table_mut()
        .expect("cost table");
    let prices = cost
        .entry("prices")
        .or_insert(default_prices)
        .as_table_mut()
        .expect("prices table");
    let price = toml::Value::try_from(openprx::config::schema::ModelPricing {
        input: 0.0,
        output: 0.0,
        cache_write: 0.0,
        cache_read: 0.0,
    })
    .expect("serialize zero fixture price");
    let mut changed = false;
    for key in ["mock/mock".to_string(), format!("{provider}/{model}")] {
        if let Some(existing) = prices.get(&key) {
            assert_eq!(existing, &price, "owned fixture tariff must remain zero");
        } else {
            prices.insert(key, price.clone());
            changed = true;
        }
    }
    let declaration = toml::Value::try_from(openprx::config::schema::ProviderModelConfig {
        provider: provider.to_string(),
        model: Some(model.to_string()),
        operations: Some(vec![openprx::config::schema::ModelOperationSetting::Chat]),
        native_tools: Some(true),
        vision_input: None,
        streaming: None,
        structured_output: None,
        tool_schema_dialect: None,
        tool_call_dialect: None,
        context_window: None,
    })
    .expect("serialize fixture model declaration");
    let providers = document
        .as_table_mut()
        .expect("chat config table")
        .entry("providers")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .expect("providers table");
    let models = providers
        .entry("models")
        .or_insert_with(|| toml::Value::Array(Vec::new()))
        .as_array_mut()
        .expect("provider model array");
    if !models.iter().any(|entry| entry == &declaration) {
        models.push(declaration);
        changed = true;
    }
    // Repeated commands on one harness must not rewrite a live daemon's config.
    if !changed {
        return;
    }
    let encoded = toml::to_string_pretty(&document).expect("serialize priced chat config");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .expect("open owned chat config")
        .write_all(encoded.as_bytes())
        .expect("write fixture tariff");
}

#[test]
fn owned_chat_fixture_tariff_preserves_preexisting_config_keys() {
    let guard = new_harness_guard().expect("create owned chat config harness");
    let path = guard.config_dir.join("config.toml");
    let original_text = r#"
default_provider = "mock"
default_model = "mock"

[autonomy]
level = "readonly"
workspace_only = true

[chat.daemon]
url = "http://127.0.0.1:1"
token = ""

[fixture_metadata]
label = "prx_fixture"
values = [1, 2, 3]
"#;
    std::fs::write(&path, original_text).expect("write preexisting chat config");
    let original = original_text.parse::<toml::Table>().expect("parse original document");
    prepare_owned_chat_fixture(&guard, "mock", "mock");
    let encoded = std::fs::read_to_string(&path).expect("read priced document");
    let round_trip = encoded.parse::<toml::Table>().expect("parse priced document");
    for (key, value) in &original {
        assert_eq!(round_trip.get(key), Some(value), "preexisting config key changed");
    }
    let price = round_trip
        .get("cost")
        .and_then(|cost| cost.get("prices"))
        .and_then(|prices| prices.get("mock/mock"))
        .and_then(toml::Value::as_table)
        .expect("qualified mock fixture price");
    for field in ["input", "output", "cache_write", "cache_read"] {
        assert_eq!(price.get(field).and_then(toml::Value::as_float), Some(0.0));
    }
    let modified = std::fs::metadata(&path)
        .expect("priced config metadata")
        .modified()
        .expect("priced config mtime");
    prepare_owned_chat_fixture(&guard, "mock", "mock");
    assert_eq!(std::fs::read_to_string(&path).expect("reread priced config"), encoded);
    assert_eq!(
        std::fs::metadata(&path)
            .expect("unchanged config metadata")
            .modified()
            .expect("unchanged config mtime"),
        modified
    );
}

fn build_chat_command_in(guard: &HarnessGuard, extra_args: &[&str], extra_env: &[(&str, &str)]) -> Command {
    prepare_owned_chat_fixture(guard, "mock", "mock");
    build_unprepared_chat_command_in(guard, extra_args, extra_env)
}

fn build_unprepared_chat_command_in(guard: &HarnessGuard, extra_args: &[&str], extra_env: &[(&str, &str)]) -> Command {
    build_provider_chat_command_in(guard, "mock", "mock", extra_args, extra_env)
}

/// `prx chat -p <provider> --model <model>` with the hermetic environment.
fn build_provider_chat_command_in(
    guard: &HarnessGuard,
    provider: &str,
    model: &str,
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> Command {
    let mut cmd = Command::new(prx_binary());
    cmd.current_dir(&guard.workspace_dir);
    cmd.arg("chat");
    cmd.arg("-p").arg(provider);
    cmd.arg("--model").arg(model);
    for a in extra_args {
        cmd.arg(a);
    }
    // Wipe inherited env so the test doesn't accidentally pick up real
    // OpenPRX state from the developer's shell. Then layer the hermetic
    // env on top.
    cmd.env_clear();
    cmd.env("PATH", std::env::var_os("PATH").unwrap_or_default());
    cmd.env("OPENPRX_CONFIG_DIR", &guard.config_dir);
    cmd.env("OPENPRX_WORKSPACE", &guard.workspace_dir);
    cmd.env("HOME", &guard.home_dir);
    cmd.env("XDG_DATA_HOME", &guard.xdg_data);
    cmd.env("XDG_CACHE_HOME", &guard.xdg_cache);
    cmd.env("XDG_STATE_HOME", &guard.xdg_state);
    cmd.env("XDG_CONFIG_HOME", &guard.xdg_config);
    // Force reedline + BufRead fallback so banner lands on stdout.
    cmd.env("PRX_TUI", "0");
    cmd.env("NO_COLOR", "1");
    cmd.env("TERM", "xterm-256color");
    cmd.env("LANG", "C.UTF-8");
    cmd.env("LC_ALL", "C.UTF-8");
    // Silence tracing so test output isn't polluted.
    cmd.env("RUST_LOG", "off");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    cmd
}

fn build_chat_command(extra_args: &[&str], extra_env: &[(&str, &str)]) -> std::io::Result<(Command, HarnessGuard)> {
    let guard = new_harness_guard()?;
    let cmd = build_chat_command_in(&guard, extra_args, extra_env);
    Ok((cmd, guard))
}

/// Spawn a `prx chat` PTY session, set a fixed 120x40 window, and configure
/// per-call expect timeouts. Panics when PTY is unavailable in the current
/// environment — a silent skip would mask "the regression test never
/// actually exercised the binary".
fn spawn_chat(extra_args: &[&str], extra_env: &[(&str, &str)]) -> (SessionGuard, HarnessGuard) {
    let (cmd, guard) = build_chat_command(extra_args, extra_env).expect("build chat command");
    let session = spawn_chat_command(cmd);
    (SessionGuard::new(session), guard)
}

#[allow(dead_code)]
fn spawn_chat_in(guard: &HarnessGuard, extra_args: &[&str], extra_env: &[(&str, &str)]) -> SessionGuard {
    let cmd = build_chat_command_in(guard, extra_args, extra_env);
    SessionGuard::new(spawn_chat_command(cmd))
}

fn spawn_chat_command(cmd: Command) -> Session {
    let mut session = match Session::spawn(cmd) {
        Ok(s) => s,
        Err(e) => {
            // Distinguish "no PTY device available" (ENXIO/ENOTTY, expected in some
            // containers) from real failures (binary not found, permission denied, etc.).
            let hint = if e.to_string().contains("No such device")
                || e.to_string().contains("not a tty")
                || e.to_string().contains("ENXIO")
                || e.to_string().contains("ENOTTY")
            {
                "This looks like a missing PTY device (ENXIO/ENOTTY). \
                 Mark the test `#[ignore = \"needs TTY\"]` if this host cannot \
                 allocate a pseudo-terminal."
            } else {
                "This does NOT look like a missing PTY device — check that the \
                 `prx` binary exists, is executable, and has the correct permissions."
            };
            panic!(
                "Failed to spawn PTY session: {e:?}\n\
                 Hint: {hint}"
            )
        }
    };
    // Fixed PTY geometry avoids width-dependent wrapping noise.
    if let Err(e) = session.get_process_mut().set_window_size(120, 40) {
        let _ = writeln!(
            std::io::stderr(),
            "warning: set_window_size failed: {e}; continuing with default size"
        );
    }
    session.set_expect_timeout(Some(PHASE_CAP));
    session
}

/// Own the actual PTY child through status polling and bounded cleanup.
/// Unknown cleanup retains the session and fixture paths and fails the test.
struct TrackedSession {
    inner: Session,
    reaped: Option<expectrl::WaitStatus>,
    deadline: TestDeadline,
    /// The last phase entered (`wait[..]` or `exit`), named in failures.
    phase: String,
    /// Output read so far, bounded by MAX_CAPTURE_BYTES, for failure reports.
    capture: Vec<u8>,
    /// The screen the output so far leaves in a 120x40 terminal.
    screen: screen::Screen,
}

impl TrackedSession {
    /// Record a phase transition with its elapsed time since the shared deadline started.
    fn enter_phase(&mut self, name: &str) {
        name.clone_into(&mut self.phase);
        let _ = writeln!(
            std::io::stderr(),
            "pty-phase {name} at {}ms",
            self.deadline.elapsed_ms()
        );
    }

    fn record(&mut self, bytes: &[u8]) {
        let room = MAX_CAPTURE_BYTES.saturating_sub(self.capture.len());
        self.capture.extend_from_slice(&bytes[..bytes.len().min(room)]);
        self.screen.process(bytes);
    }

    fn confirmed_exit(&mut self) -> std::io::Result<bool> {
        if self.reaped.is_some() {
            return Ok(true);
        }
        match self.inner.get_process().status() {
            Ok(status @ (expectrl::WaitStatus::Exited(_, _) | expectrl::WaitStatus::Signaled(_, _, _))) => {
                self.reaped = Some(status);
                Ok(true)
            }
            Ok(_) => Ok(false),
            // In particular, first ECHILD/ESRCH is unknown, never evidence.
            Err(error) => Err(std::io::Error::other(error)),
        }
    }
}

impl std::ops::Deref for TrackedSession {
    type Target = Session;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}
impl std::ops::DerefMut for TrackedSession {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

struct SessionGuard {
    inner: Option<TrackedSession>,
}

impl SessionGuard {
    /// A single-session test: its deadline starts now, with TEST_BUDGET.
    fn new(session: Session) -> Self {
        Self::with_deadline(session, TestDeadline::new(TEST_BUDGET))
    }

    /// A session whose waits share `deadline` with other sessions of the same scenario.
    fn with_deadline(session: Session, deadline: TestDeadline) -> Self {
        Self {
            inner: Some(TrackedSession {
                inner: session,
                reaped: None,
                deadline,
                phase: "spawned".to_owned(),
                capture: Vec::new(),
                screen: screen::Screen::new(),
            }),
        }
    }

    fn session(&mut self) -> &mut TrackedSession {
        // Invariant: `inner` is only `None` after explicit `into_session()` (none here)
        // or after `Drop` runs (no further access possible).
        self.inner.as_mut().expect("SessionGuard accessed after drop")
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let Some(mut session) = self.inner.take() else { return };
        let still_owned = match session.confirmed_exit() {
            Ok(true) => return,
            Ok(false) => true,
            Err(_) => false,
        };
        // First ECHILD/ESRCH is unknown: do not signal a potentially reused PID.
        if still_owned {
            let _ = session.get_process_mut().signal(expectrl::Signal::SIGKILL);
            let deadline = Instant::now() + CLEANUP_BUDGET;
            while Instant::now() < deadline {
                match session.confirmed_exit() {
                    Ok(true) => return,
                    Ok(false) => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
        }
        // Dependency Drop has its own signal/sleep retries and may panic.
        // Retain unknown ownership instead of entering that implicit path.
        std::mem::forget(session);
        let _ = writeln!(
            std::io::stderr(),
            "PTY cleanup UNKNOWN; scratch retained; no descendant-exit claim"
        );
        assert!(
            std::thread::panicking(),
            "PTY cleanup did not confirm direct-child reap"
        );
    }
}

impl Drop for HarnessGuard {
    fn drop(&mut self) {
        if std::thread::panicking()
            && let Some(root) = self.tempdir.take()
        {
            let _ = writeln!(
                std::io::stderr(),
                "PTY failure scratch retained: {}",
                root.keep().display()
            );
        }
    }
}

/// Read from the PTY until `needle` appears in the accumulated buffer or
/// `deadline` is hit. Whenever a `ESC[6n` DSR cursor-position query is seen
/// in the stream, write back a synthetic `ESC[1;1R` reply so reedline /
/// crossterm don't block on a non-existent terminal emulator.
///
/// Returns the complete accumulated buffer on success. On timeout panics
/// with the captured buffer so the failure message is actionable.
fn read_until_with_dsr(session: &mut TrackedSession, needle: &str, total: Duration) -> String {
    read_until_all_with_dsr(session, &[needle], total)
}

/// Wait for every needle in one accumulated capture, under a single deadline.
fn read_until_all_with_dsr(session: &mut TrackedSession, needles: &[&str], total: Duration) -> String {
    assert!(!needles.is_empty(), "test: PTY wait requires at least one needle");
    // Each wait takes min(its cap, what is left of the shared deadline).
    let total = total.min(session.deadline.remaining());
    session.enter_phase(&format!("wait[{}]", needles.join(" | ")));
    let deadline = Instant::now() + total;
    let mut accum: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    // Set once the process has exited; the next empty read then ends the wait.
    let mut exited = false;
    loop {
        // 1. drain any pending bytes
        match session.try_read(&mut buf) {
            Ok(0) => {
                // EOF
                let s = String::from_utf8_lossy(&accum).into_owned();
                if needles.iter().all(|needle| s.contains(needle)) {
                    return s;
                }
                let needle = missing_pty_needle(&s, needles);
                panic!("PTY hit EOF before `{needle}` appeared. Captured:\n----\n{s}\n----");
            }
            Ok(n) => {
                assert!(
                    accum.len() + n <= MAX_CAPTURE_BYTES,
                    "test: PTY output exceeded the capture limit while waiting for {needles:?}"
                );
                accum.extend_from_slice(&buf[..n]);
                session.record(&buf[..n]);
                // Reply to every DSR query we've seen but not yet acked.
                while let Some(pos) = window(&accum, DSR_QUERY) {
                    // Replace the query in-place with empty bytes so we don't
                    // re-detect on the next pass.
                    for b in &mut accum[pos..pos + DSR_QUERY.len()] {
                        *b = 0;
                    }
                    if let Err(e) = session.send(DSR_REPLY) {
                        eprintln!("warning: failed to send DSR reply: {e}");
                    }
                }
                let view = String::from_utf8_lossy(&accum);
                if needles.iter().all(|needle| view.contains(needle)) {
                    return view.into_owned();
                }
                // The ratatui path skips blank cells it does not need to
                // repaint, so text in the default style can be on screen
                // without being in the raw stream. Match the visible screen
                // too, and hand it back after the raw capture.
                let visible = session.screen.contents();
                if needles
                    .iter()
                    .all(|needle| view.contains(needle) || visible.contains(needle))
                {
                    return format!("{view}\n{visible}");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if exited {
                    let s = String::from_utf8_lossy(&accum).into_owned();
                    let needle = missing_pty_needle(&s, needles);
                    panic!("the chat process exited before `{needle}` appeared. Captured:\n----\n{s}\n----");
                }
                // No data right now: check the process is still there (one
                // more read drains what it wrote before exiting), then yield.
                exited = matches!(session.confirmed_exit(), Ok(true));
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let s = String::from_utf8_lossy(&accum).into_owned();
                let needle = missing_pty_needle(&s, needles);
                panic!("PTY read error before `{needle}`: {e}. Captured:\n----\n{s}\n----");
            }
        }
        if Instant::now() >= deadline {
            let s = String::from_utf8_lossy(&accum).into_owned();
            let needle = missing_pty_needle(&s, needles);
            panic!(
                "timeout in phase `{}` waiting for `{needle}` after {total:?}. Captured ({} bytes):\n----\n{s}\n----\nScreen:\n----\n{}\n----",
                session.phase,
                accum.len(),
                session.screen.contents()
            );
        }
    }
}

fn missing_pty_needle<'a>(capture: &str, needles: &[&'a str]) -> &'a str {
    needles
        .iter()
        .copied()
        .find(|needle| !capture.contains(needle))
        .unwrap_or("<all needles present>")
}

/// Reply once per `ESC[6n` occurrence seen in `chunk`, using a cross-chunk
/// accumulation buffer so queries that straddle read boundaries are never
/// missed. The caller passes `pending` by &mut so state persists across
/// multiple calls within the same polling loop.
///
/// A single read can return several DSR queries back-to-back (reedline prints
/// a few during init); replying only once leaves the others unanswered and
/// reedline parks forever.
fn ack_all_dsr_with_pending(session: &mut TrackedSession, chunk: &[u8], pending: &mut String) {
    // Append fresh bytes to the cross-chunk accumulation buffer.
    pending.push_str(&String::from_utf8_lossy(chunk));

    // Scan and consume all complete DSR queries from the front of the buffer.
    // We drain bytes as we go so the buffer never grows unboundedly.
    let dsr_query_str = "\x1b[6n";
    while let Some(idx) = pending.find(dsr_query_str) {
        // Discard everything before the query, then discard the query itself.
        pending.drain(..idx + dsr_query_str.len());
        if let Err(e) = session.send(DSR_REPLY) {
            eprintln!("warning: failed to send DSR reply: {e}");
            return;
        }
    }

    // After consuming all complete queries, keep only any trailing bytes that
    // might be the start of an incomplete ESC sequence (at most 3 bytes: an
    // `\x1b` that has not yet been followed by `[6n`). Everything else is
    // already-processed output that we don't need to hold on to.
    //
    // `\x1b[6n` is 4 bytes, so a tail shorter than 4 bytes starting with `\x1b`
    // is the only possible "half-sequence" we need to preserve.
    let drain_to = pending
        .rfind('\x1b')
        .filter(|&i| pending.len() - i < dsr_query_str.len())
        .unwrap_or(pending.len());
    // Ensure we drain only up to a valid UTF-8 char boundary.
    let safe_drain_to = (0..=drain_to).rev().find(|&i| pending.is_char_boundary(i)).unwrap_or(0);
    pending.drain(..safe_drain_to);
}

/// Drain any pending bytes from the PTY without blocking, replying to any
/// DSR queries encountered. Used between commands to keep reedline happy.
///
/// Uses a persistent `pending` buffer across chunks so that DSR queries
/// straddling read boundaries are never missed.
fn drain_with_dsr(session: &mut TrackedSession, total: Duration) {
    let deadline = Instant::now() + total;
    let mut buf = [0u8; 4096];
    let mut pending = String::new();
    while Instant::now() < deadline {
        match session.try_read(&mut buf) {
            Ok(0) => return,
            Ok(n) => ack_all_dsr_with_pending(session, &buf[..n], &mut pending),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return,
        }
    }
}

/// First-occurrence substring search byte-wise. Returned index is into the
/// haystack. None when not found.
fn window(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Wait up to `total` for the child process to exit. Returns true only when
/// the owner has recorded Exited/Signaled, not merely because the PTY fd
/// produced a read error or a wait returned ECHILD without recorded evidence.
///
/// Previously, any non-WouldBlock read error was treated as "process exited",
/// which could hide hang regressions: a live process that triggers a transient
/// I/O error (e.g. EPIPE on the slave PTY side) would falsely look like it
/// exited. We now keep draining for DSR purposes but authoritative exit
/// detection uses owner-recorded Exited/Signaled status.
fn wait_for_owner_exit(session: &mut TrackedSession, total: Duration) -> bool {
    let total = total.min(session.deadline.remaining());
    session.enter_phase("exit");
    let deadline = Instant::now() + total;
    let mut pending_dsr = String::new();
    while Instant::now() < deadline {
        // Keep draining + replying to DSR while we wait so a still-alive
        // reedline doesn't sit blocked on a cursor query.
        let mut buf = [0u8; 4096];
        match session.try_read(&mut buf) {
            Ok(0) => {
                // EOF on the PTY stream — still need to confirm via owner status.
            }
            Ok(n) => {
                session.record(&buf[..n]);
                ack_all_dsr_with_pending(session, &buf[..n], &mut pending_dsr);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => {
                // Log the error but do NOT treat it as proof of exit — the
                // process may still be alive with a broken PTY stream.
                eprintln!("wait_for_exit: PTY read error ({e}); continuing owner status check");
            }
        }
        // Authoritative exit check: ask the OS whether the child is still alive.
        match session.confirmed_exit() {
            Ok(true) => return true,
            Ok(false) => std::thread::sleep(Duration::from_millis(40)),
            Err(e) => {
                // A transient waitpid/PTY race here is not proof of a clean
                // process exit. Keep polling until the deadline so SessionGuard
                // does not kill a still-flushing chat process before session
                // persistence reaches disk.
                eprintln!("wait_for_exit: status error ({e}); continuing until deadline");
                std::thread::sleep(Duration::from_millis(40));
            }
        }
    }
    false
}

/// Wait for the chat process to exit, then require a graceful exit: `Exited(_, 0)`.
/// A signal death (`Signaled`), a non-zero status or a process still alive at the
/// end of the wait fails the test. The panic names the phase, the wait status and
/// the bounded capture.
fn wait_for_graceful_exit(session: &mut TrackedSession) {
    let exited = wait_for_owner_exit(session, PHASE_CAP);
    match &session.reaped {
        Some(expectrl::WaitStatus::Exited(_, 0)) => {}
        status => panic!(
            "chat did not exit gracefully: phase `{}`, exited within the wait: {exited}, wait status: {status:?}, \
             budget left: {:?}. Captured ({} bytes):\n----\n{}\n----",
            session.phase,
            session.deadline.remaining(),
            session.capture.len(),
            String::from_utf8_lossy(&session.capture)
        ),
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

// ─── Pure-mode PTY E2E coverage ─────────────────────────────────────────────
//
// The single reducer/driver route is the default path, and session persistence is
// taken over by the reducer's `Effect::SaveSession`.
//
// These two tests are the key regression guards for the Pure-only path:
//   - mock_response_works: an end-to-end Pure-mode conversation runs (input -> driver -> render)
//   - tool_call_completes: the driver attaches tools_registry automatically

// ─── S4-A Commit 0: minimal E2E over the real ratatui path ───────────────────
//
// All 14 existing PTY tests inject `PRX_TUI=0` into the child process and land on the
// reedline + BufRead fallback, leaving the real ratatui path (`run_tui_unified_loop`)
// with zero regression coverage. S4-A must have regression coverage of the real path
// before switching the render source, hence these 3 added tests:
//   - banner rendering (visible at startup)
//   - streaming mock response rendering
//   - double Ctrl+C exit
//
// Injecting `PRX_TUI=1` through `extra_env` overrides the default `PRX_TUI=0` and makes
// chat::run take `TerminalGuard::enter()` + `spawn_tui_unified_loop`. ratatui uses
// `Viewport::Inline` and does not enter the alt-screen, so the bytes still go to the main
// buffer where the PTY scraper can capture them. The banner goes out through
// `chat_mirror.lock().push_system_message(&banner)` followed by `terminal.insert_before`
// writing to stdout (mod.rs:1084 + 2590).

// ─── Real ratatui path + Pure-mode snapshot, end to end ─────────────────────
//
// Checks that:
//   - the reducer as single source drives ratatui rendering (UiSnapshot watch path)
//   - banner / mock response / tool call / wide characters all render correctly

// ─── S5 P0-1: protocol-level PTY regression (anthropic / openai / gemini flavor) ─
//
// Real LLMs are unreachable without an API key, so this group emits a complete script
// (delta + reasoning + tool + final) on the streaming path through MockEnvProvider's
// OPENPRX_MOCK_SCRIPT, covering the driver's protocol-layer regressions across provider
// flavors.

// ── Daemon-assigned work (c2) ────────────────────────────────────────────────
//
// The loop this covers is the one a person actually asks for: another process
// hands `prx chat` a task, chat runs it in its ordinary turn machinery, and the
// answer goes back. Only a real binary against a real socket can show that,
// because every interesting part of it — enrolling before a prompt appears,
// pulling off the input loop, acknowledging on the *next* pull, reporting when
// the turn ends, and withdrawing on exit — is about ordering between a process
// and a peer, not about a function's return value.

#[derive(Default)]
struct FakeDaemonState {
    registered_label: Option<String>,
    /// How many times a chat registered. A daemon restart is not a new process
    /// here — it is this counter going up a second time.
    registrations: usize,
    /// The session id handed out by the most recent registration.
    session_id: String,
    /// One assignment, handed out on the first pull and never again.
    pending: Option<(String, String, String)>,
    /// Set to model a restart: the registry is process memory, so a restarted
    /// daemon refuses every pull from a session registered before it.
    forgot_registrations: bool,
    /// The `ack` array of every pull, in order.
    pull_acks: Vec<Vec<String>>,
    /// Every reported result: (assignment id, status, summary).
    results: Vec<(String, String, String)>,
    deregistered: bool,
}

fn answer(request_line: &str, body: &str, state: &std::sync::Mutex<FakeDaemonState>) -> (u16, String) {
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    let mut state = state.lock().expect("fake daemon state");
    if method == "POST" && path == "/api/chat-sessions/register" {
        state.registered_label = Some(json_string(body, "label"));
        state.registrations += 1;
        state.forgot_registrations = false;
        let id = format!("sess-{}", state.registrations);
        state.session_id.clone_from(&id);
        return (
            200,
            format!(
                r#"{{"session_id":"{id}","session_ref":"9b2e0f7c","token":"tok-1","label":"workspace","registered_at_unix_ms":1}}"#
            ),
        );
    }
    // A restarted daemon knows nothing about a session registered before it,
    // and says so in the shape the real one does: `404`, with the registry's
    // own machine tag next to the sentence.
    if state.forgot_registrations && path.starts_with("/api/chat-sessions/") {
        return (
            404,
            r#"{"error":"no chat session with that id is registered; `GET /api/chat-sessions` lists the live ones","code":"unknown_session"}"#
                .to_string(),
        );
    }
    if method == "POST" && path.ends_with("/inbox/pull") {
        state.pull_acks.push(json_string_array(body, "ack"));
        let session_id = state.session_id.clone();
        return match state.pending.take() {
            Some((id, task, disposition)) => (
                200,
                format!(
                    r#"{{"assignments":[{{"assignment_id":"{id}","session_id":"{session_id}","task":"{task}","disposition":"{disposition}","deliveries":1,"created_at_unix_ms":1,"work_id":"w1","origin_channel":"wacli","origin_ref":"3d1a4f5b"}}],"acked":0,"requeued":0,"queued_remaining":0}}"#
                ),
            ),
            None => (
                200,
                r#"{"assignments":[],"acked":0,"requeued":0,"queued_remaining":0}"#.to_string(),
            ),
        };
    }
    if method == "POST" && path.ends_with("/result") {
        let id = json_string(body, "assignment_id");
        let status = json_string(body, "status");
        let summary = json_string(body, "summary");
        state.results.push((id.clone(), status.clone(), summary));
        return (
            200,
            format!(r#"{{"assignment_id":"{id}","status":"{status}","seq":1}}"#),
        );
    }
    if method == "DELETE" && path.starts_with("/api/chat-sessions/") {
        state.deregistered = true;
        let id = state.session_id.clone();
        return (200, format!(r#"{{"session_id":"{id}","discarded":0}}"#));
    }
    (200, r#"{"error":"unexpected request"}"#.to_string())
}

/// Pull one JSON string field out of a flat body. Enough for the four keys this
/// test reads, and it unescapes the two sequences chat can actually emit.
fn json_string(body: &str, key: &str) -> String {
    let needle = format!("\"{key}\":\"");
    let Some(start) = body.find(&needle) else {
        return String::new();
    };
    let rest = &body[start + needle.len()..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => break,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => break,
            },
            other => out.push(other),
        }
    }
    out
}

fn json_string_array(body: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\":[");
    let Some(start) = body.find(&needle) else {
        return Vec::new();
    };
    let rest = &body[start + needle.len()..];
    let Some(end) = rest.find(']') else {
        return Vec::new();
    };
    rest[..end]
        .split(',')
        .map(|item| item.trim().trim_matches('"').to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

#[path = "chat_pty_e2e/banner_and_mock.rs"]
mod banner_and_mock;

#[path = "chat_pty_e2e/ratatui_snapshot.rs"]
mod ratatui_snapshot;
