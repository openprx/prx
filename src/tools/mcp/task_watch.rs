//! Watchers of MCP tasks that run past the call that started them: a task
//! started with `background: true`, and a task still working when the
//! operator's `request_timeout_ms` ended the inline wait.
//!
//! A watcher polls the task (`McpTool::watch_poll`) until it ends and sends
//! the end, with the full result or the server's error, as a mailbox message
//! to the session that started it; the message wakes that session like any
//! mailbox input. A new input request of the task is sent the same way, once.
//!
//! - Exactly once: the poll that removes the task's record delivers its end.
//!   A record already gone (the model fetched the result with `task op=get`,
//!   an inline wait saw the end, or the wait was cancelled) ends the watcher
//!   without a message.
//! - Nothing is held between polls: no lock, no registry, no session slot. A
//!   poll uses the newest live registry of the workspace; with none left (the
//!   process is shutting down) the watcher ends. Runtime shutdown drops it.
//!   Each watcher is a root row of the process work registry
//!   (`crate::runtime::registry`), so an operator sees it and can end it by id.
//! - A watcher whose session is gone (two checks in a row) ends without a
//!   message; the task keeps running on the server.
//! - Watchers live in memory only; nothing is persisted, so a restart cannot
//!   deliver twice. They need the SQLite backend, as all mailbox delivery does.
//! - Logs name the server only, never task ids, inputs, outputs or error text.

use super::McpTool;
use super::notify::{self, Delivery, Notice};
use super::subscriptions::{self, Hub, SubscriberKey};
use super::tasks::WatchStep;
use anyhow::anyhow;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// How often a watcher checks that its session still exists.
const SESSION_CHECK_EVERY: Duration = Duration::from_secs(60);

/// The longest wait between two polls after failed polls (a back-off, not a
/// limit: the watcher keeps polling).
const MAX_RETRY_WAIT: Duration = Duration::from_secs(60);

/// The tasks being watched, by server and task id; one watcher per task.
static WATCHED: LazyLock<Mutex<HashSet<(String, String)>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// How many tasks of `server` a watcher follows (status read-out).
pub(super) fn watched_count(server: &str) -> usize {
    WATCHED.lock().iter().filter(|(owner, _)| owner == server).count()
}

/// How many MCP tasks are watched in this process, all servers: the live
/// background tasks the chat status line counts.
pub(crate) fn watched_total() -> usize {
    WATCHED.lock().len()
}

/// Whether a watcher delivers the end of a task.
pub(super) enum Watch {
    /// A watcher runs for the task (started now or before).
    Watching,
    /// No watcher; the fixed reason says why.
    Unavailable(&'static str),
}

impl Watch {
    /// The model-facing sentence for the call result.
    pub(super) fn note(&self) -> String {
        match self {
            Self::Watching => "PRX sends the end of this task into this session as a message, with the full result; \
                               polling is not needed."
                .to_owned(),
            Self::Unavailable(reason) => format!(
                "PRX cannot send the end of this task into this session ({reason}); check it with mcp_call action=task op=get."
            ),
        }
    }
}

/// Start a watcher for `task_id` of `server` unless one runs already. Must be
/// called inside the `mcp_call` that started (or last waited for) the task:
/// its receipt names the session that gets the end.
pub(super) fn watch(tool: &McpTool, server: &str, task_id: &str) -> Watch {
    let Some(hub) = subscriptions::hub_for(tool) else {
        return Watch::Unavailable("this tool registry has no session delivery");
    };
    let Some((_, config)) = hub.newest_owner() else {
        return Watch::Unavailable("no live MCP registry");
    };
    if config.memory.backend != "sqlite" {
        return Watch::Unavailable("session messages need the SQLite memory backend");
    }
    let Ok((caller, chain_event)) = caller_key() else {
        return Watch::Unavailable("the call has no session context");
    };
    let key = (server.to_owned(), task_id.to_owned());
    if !WATCHED.lock().insert(key.clone()) {
        return Watch::Watching;
    }
    tracing::debug!(server = server, "MCP task watch started");
    tokio::spawn(run(hub, Watched(key), caller, chain_event));
    Watch::Watching
}

/// The session of this `mcp_call` from its receipt, and the receipt's source
/// event (the chain the messages continue), as subscriptions take them.
fn caller_key() -> anyhow::Result<(SubscriberKey, Option<String>)> {
    let caller = crate::tools::execution::current_child_call_context()
        .ok_or_else(|| anyhow!("task watch needs a session context"))?;
    caller.verify_tool("mcp_call")?;
    let envelope = &caller.context().envelope;
    let key = SubscriberKey {
        owner: envelope.resolved_owner_id(),
        session: envelope.session_key.to_string(),
        agent: envelope.agent_id.as_deref().unwrap_or("main").to_string(),
    };
    Ok((key, envelope.source_message_event_id.clone()))
}

/// A watched task; leaving the set when the watcher ends or is dropped.
struct Watched((String, String));

impl Drop for Watched {
    fn drop(&mut self) {
        WATCHED.lock().remove(&self.0);
    }
}

/// Run one watcher as a root row of the work registry (it is spawned, so it
/// has no parent work), ending at once when that row is killed.
async fn run(hub: Arc<Hub>, watched: Watched, caller: SubscriberKey, chain_event: Option<String>) {
    let cancel = tokio_util::sync::CancellationToken::new();
    let _work = crate::runtime::registry::register_tool_call(
        &format!("mcp task watch {}", watched.0.0),
        None,
        Some(cancel.clone()),
    );
    tokio::select! {
        () = cancel.cancelled() => tracing::debug!(server = watched.0.0.as_str(), "MCP task watch ended by a kill"),
        () = watch_loop(&hub, &watched, caller, chain_event) => {}
    }
}

async fn watch_loop(hub: &Hub, watched: &Watched, caller: SubscriberKey, chain_event: Option<String>) {
    let (server, task_id) = (watched.0.0.as_str(), watched.0.1.as_str());
    let mut interval = super::tasks::next_interval(server, task_id);
    let mut failures: u32 = 0;
    let mut gone: u32 = 0;
    let mut last_check = Instant::now();
    loop {
        tokio::time::sleep(interval).await;
        if !super::tasks::is_live(server, task_id) {
            tracing::debug!(
                server = server,
                "MCP task watch ended: the end was taken by another poll"
            );
            return;
        }
        let Some((tool, config)) = hub.newest_owner() else {
            tracing::debug!(server = server, "MCP task watch ended: no live MCP registry");
            return;
        };
        let step = tool.watch_poll(server, task_id).await;
        drop(tool);
        let text = match step {
            WatchStep::Working(next) => {
                interval = next;
                failures = 0;
                if last_check.elapsed() >= SESSION_CHECK_EVERY {
                    last_check = Instant::now();
                    if notify::check_receiver(Arc::clone(&config), caller.clone()).await == Delivery::SessionGone {
                        gone += 1;
                        // The receiver can be briefly absent (a config rewrite):
                        // stop only on a second miss in a row.
                        if gone >= 2 {
                            tracing::debug!(server = server, "MCP task watch ended: the session is gone");
                            return;
                        }
                    } else {
                        gone = 0;
                    }
                }
                continue;
            }
            WatchStep::Retry => {
                failures = failures.saturating_add(1);
                interval = retry_wait(interval, failures);
                tracing::debug!(server = server, "MCP task watch poll failed; polling again");
                continue;
            }
            WatchStep::Released => {
                tracing::debug!(
                    server = server,
                    "MCP task watch ended: the end was taken by another poll"
                );
                return;
            }
            WatchStep::Input(request) => {
                failures = 0;
                interval = super::tasks::next_interval(server, task_id);
                let text = Notice::TaskInput {
                    server,
                    task_id,
                    request: &request,
                }
                .text();
                if report(
                    server,
                    notify::deliver(Arc::clone(&config), caller.clone(), chain_event.clone(), text).await,
                ) {
                    return;
                }
                continue;
            }
            WatchStep::Ended(result) => ended_text(server, task_id, result),
        };
        report(server, notify::deliver(config, caller, chain_event, text).await);
        return;
    }
}

/// The message for a task's end: the rendered result in full, or the error
/// with secrets redacted as a tool error is.
fn ended_text(server: &str, task_id: &str, result: anyhow::Result<(bool, String)>) -> String {
    let (outcome, result) = match result {
        Ok((true, output)) => ("completed", output),
        Ok((false, output)) => ("completed with a tool error", output),
        Err(error) => (
            "failed",
            crate::security::redaction::redact_provider_text(&format!("{error:#}")),
        ),
    };
    Notice::TaskEnded {
        server,
        task_id,
        outcome,
        result: &result,
    }
    .text()
}

/// Log the outcome of one delivery; `true` when the session is gone and the
/// watcher should end.
fn report(server: &str, outcome: Delivery) -> bool {
    match outcome {
        Delivery::Delivered => {
            tracing::debug!(server = server, "MCP task message delivered");
            false
        }
        Delivery::SessionGone => {
            tracing::debug!(server = server, "MCP task message not sent: the session is gone");
            true
        }
        Delivery::Undelivered(reason) => {
            tracing::warn!(server = server, reason = reason, "MCP task message not delivered");
            false
        }
    }
}

/// The wait after `failures` failed polls in a row: doubled each time up to
/// [`MAX_RETRY_WAIT`]; a longer interval the server asked for is kept.
fn retry_wait(current: Duration, failures: u32) -> Duration {
    if failures <= 1 {
        return current;
    }
    current.max(current.saturating_mul(2).min(MAX_RETRY_WAIT))
}
