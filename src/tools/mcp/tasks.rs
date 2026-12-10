//! MCP tasks extension (`io.modelcontextprotocol/tasks`, protocol 2026-07-28):
//! a server may answer `tools/call` with a task instead of a result.
//!
//! - Inline (the default): PRX polls `tasks/get` until the task ends and
//!   renders the final result like a normal call result. The wait has no
//!   deadline of its own; only an operator-set `request_timeout_ms` ends it,
//!   and then PRX returns the task id without cancelling the task.
//! - Background (`mcp_call action=call background=true`): PRX returns the task
//!   id at once; the model checks or cancels it with `mcp_call action=task`.
//!   A watcher (`task_watch.rs`) polls the task too and sends its end into the
//!   starting session, as it does for a task still working at the operator's
//!   `request_timeout_ms`. Whichever poll removes the record of a terminal
//!   task delivers its result; a removed record means it was delivered.
//! - A task that asks for input (`input_required`) becomes an input handle
//!   (`input_required.rs`); `respond` answers it through `tasks/update`.
//!
//! Polls run at the server's `pollIntervalMs`, never faster than every 500 ms
//! (a busy-loop guard). Between polls nothing is held: no lock, no session
//! slot, no lifecycle guard. Dropping an inline wait (turn cancel, shutdown)
//! sends one `tasks/cancel` from a spawned task and never blocks the drop.
//! Logs name the server and the task status only, never task inputs, outputs
//! or error text.

use super::McpTool;
use super::input_required::{self, PendingKind};
use super::resources::{self, AttachedPeer};
use super::result::render_call_result;
use super::task_watch;
use super::within;
use crate::tools::traits::ToolResult;
use anyhow::{anyhow, bail};
use parking_lot::Mutex;
use rmcp::RoleClient;
use rmcp::model::{
    CallToolResult, CancelTaskParams, CreateTaskResult, GetTaskParams, InputRequests, JsonObject, TaskPayload,
    TaskStatus,
};
use rmcp::service::{Peer, ServiceError};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// The shortest interval between two polls of one task.
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// A task PRX knows of: started by a call of this process and not yet seen in
/// a terminal state.
struct TaskRecord {
    started: Instant,
    /// The server's `ttlMs` (`None`: unlimited).
    ttl_ms: Option<u64>,
    /// The last `pollIntervalMs` the server suggested.
    poll_interval_ms: Option<u64>,
    /// Input request keys already answered through `tasks/update`. Keys are
    /// unique over a task's lifetime, so a poll that still shows only these
    /// keys (the update is eventually consistent) is not a new request.
    answered: HashSet<String>,
    /// Input request keys some poll already gave out as a handle; the watcher
    /// does not hand out the same request twice.
    issued: HashSet<String>,
}

/// Every live task of the process, by server and task id. No cap and no
/// expiry: an entry ends when a poll sees the task end or the server no
/// longer knows it.
static TASKS: LazyLock<Mutex<HashMap<(String, String), TaskRecord>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn remember(server: &str, task_id: &str, ttl_ms: Option<u64>, poll_interval_ms: Option<u64>) {
    let mut tasks = TASKS.lock();
    let record = tasks
        .entry((server.to_owned(), task_id.to_owned()))
        .or_insert_with(|| TaskRecord {
            started: Instant::now(),
            ttl_ms,
            poll_interval_ms,
            answered: HashSet::new(),
            issued: HashSet::new(),
        });
    record.ttl_ms = ttl_ms;
    record.poll_interval_ms = poll_interval_ms.or(record.poll_interval_ms);
}

/// Drop the record of a task; `true` when this call removed it, which makes
/// the caller the one that delivers the task's end.
fn forget(server: &str, task_id: &str) -> bool {
    TASKS.lock().remove(&(server.to_owned(), task_id.to_owned())).is_some()
}

/// Whether PRX still has a record of the task (it has not been seen ending).
pub(super) fn is_live(server: &str, task_id: &str) -> bool {
    TASKS.lock().contains_key(&(server.to_owned(), task_id.to_owned()))
}

/// How many live tasks of `server` PRX holds a record of (status read-out).
pub(super) fn live_count(server: &str) -> usize {
    TASKS.lock().keys().filter(|(owner, _)| owner == server).count()
}

/// The wait before the next poll of a task, from its last suggested interval.
pub(super) fn next_interval(server: &str, task_id: &str) -> Duration {
    poll_interval(
        TASKS
            .lock()
            .get(&(server.to_owned(), task_id.to_owned()))
            .and_then(|record| record.poll_interval_ms),
    )
}

/// Record keys answered through `tasks/update`.
pub(super) fn note_answered(server: &str, task_id: &str, keys: impl IntoIterator<Item = String>) {
    let mut tasks = TASKS.lock();
    let record = tasks
        .entry((server.to_owned(), task_id.to_owned()))
        .or_insert_with(|| TaskRecord {
            started: Instant::now(),
            ttl_ms: None,
            poll_interval_ms: None,
            answered: HashSet::new(),
            issued: HashSet::new(),
        });
    record.answered.extend(keys);
}

/// Whether every key of `requests` was answered already (or, with
/// `or_issued`, at least given out as a handle).
fn known_input(server: &str, task_id: &str, requests: &InputRequests, or_issued: bool) -> bool {
    TASKS
        .lock()
        .get(&(server.to_owned(), task_id.to_owned()))
        .is_some_and(|record| {
            requests
                .keys()
                .all(|key| record.answered.contains(key) || (or_issued && record.issued.contains(key)))
        })
}

/// Record the keys of `requests` as given out in a handle.
fn note_issued(server: &str, task_id: &str, requests: &InputRequests) {
    if let Some(record) = TASKS.lock().get_mut(&(server.to_owned(), task_id.to_owned())) {
        record.issued.extend(requests.keys().cloned());
    }
}

/// A note for a task the server no longer answers for, when its `ttlMs` has
/// passed since PRX saw it start.
fn ttl_note(server: &str, task_id: &str) -> String {
    TASKS
        .lock()
        .get(&(server.to_owned(), task_id.to_owned()))
        .and_then(|record| {
            let ttl = record.ttl_ms?;
            (record.started.elapsed() >= Duration::from_millis(ttl))
                .then(|| format!("; the task's server ttlMs of {ttl} ms has passed"))
        })
        .unwrap_or_default()
}

fn poll_interval(suggested: Option<u64>) -> Duration {
    Duration::from_millis(suggested.unwrap_or(0)).max(MIN_POLL_INTERVAL)
}

/// A `CreateTaskResult` answer to a `tools/call`, carried out of the call
/// paths as an error so the dispatcher can wait for the task or hand its id
/// to the model ([`McpTool::settle_task`]).
pub(super) struct TaskSignal(CreateTaskResult);

impl TaskSignal {
    pub(super) const fn new(result: CreateTaskResult) -> Self {
        Self(result)
    }
}

impl std::fmt::Display for TaskSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MCP server started a task")
    }
}

impl std::fmt::Debug for TaskSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TaskSignal")
    }
}

impl std::error::Error for TaskSignal {}

/// Sends one `tasks/cancel` when an inline wait is dropped before the task
/// ended. Disarmed whenever the wait returns on its own.
struct CancelOnDrop {
    server: String,
    task_id: String,
    peer: Option<Peer<RoleClient>>,
    limit: Duration,
    armed: bool,
}

impl CancelOnDrop {
    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let _ = forget(&self.server, &self.task_id);
        let (Some(peer), Ok(runtime)) = (self.peer.take(), tokio::runtime::Handle::try_current()) else {
            tracing::debug!(
                server = self.server.as_str(),
                "MCP task wait dropped without a live session"
            );
            return;
        };
        let server = std::mem::take(&mut self.server);
        let params = CancelTaskParams::new(std::mem::take(&mut self.task_id));
        let limit = self.limit;
        runtime.spawn(async move {
            match tokio::time::timeout(limit, peer.cancel_task(params)).await {
                Ok(Ok(())) => tracing::debug!(server = server.as_str(), "MCP task cancelled after its wait ended"),
                Ok(Err(_)) | Err(_) => tracing::debug!(
                    server = server.as_str(),
                    "MCP tasks/cancel after a dropped wait got no acknowledgement"
                ),
            }
        });
    }
}

/// What one poll found.
enum Polled {
    /// The task is still running (or shows only input already answered).
    Working {
        status: &'static str,
        message: Option<String>,
        poll_interval_ms: Option<u64>,
    },
    /// The task asks for input; the text names the new handle.
    Input(String),
    /// The task ended; the rendered result or the task's error.
    Ended(anyhow::Result<(bool, String)>),
}

/// What one poll of a watcher found.
pub(super) enum WatchStep {
    /// Still running; poll again after this wait.
    Working(Duration),
    /// A new input request; the text names the handle.
    Input(String),
    /// The task ended and this poll removed its record: deliver this.
    Ended(anyhow::Result<(bool, String)>),
    /// The poll failed and the task may still run: poll again later.
    Retry,
    /// Another poll saw the end first; nothing to deliver.
    Released,
}

impl McpTool {
    /// Turn a [`TaskSignal`] from a call path into the task's final result
    /// (inline) or its id (`background`); any other result passes through.
    pub(super) async fn settle_task(
        &self,
        result: anyhow::Result<(bool, String)>,
        server: &str,
        background: bool,
    ) -> anyhow::Result<(bool, String)> {
        let signal = match result {
            Err(error) => match error.downcast::<TaskSignal>() {
                Ok(signal) => signal,
                Err(error) => return Err(error),
            },
            done @ Ok(_) => return done,
        };
        let task = signal.0.task;
        tracing::debug!(server = server, background = background, "MCP server started a task");
        remember(server, &task.task_id, task.ttl_ms, task.poll_interval_ms);
        if background {
            let mut status = status_value(server, &task.task_id, "working", task.status_message.as_deref());
            let watch = task_watch::watch(self, server, &task.task_id);
            if let Some(object) = status.as_object_mut() {
                object.insert("on_end".to_owned(), Value::String(watch.note()));
            }
            return Ok((true, status.to_string()));
        }
        self.await_task(server, &task.task_id).await
    }

    /// Poll `task_id` until it ends, asks for input, or the operator's
    /// `request_timeout_ms` passes.
    pub(super) async fn await_task(&self, server: &str, task_id: &str) -> anyhow::Result<(bool, String)> {
        let (deadline, get_limit) = {
            let state = self.state.read();
            let config = Self::resolve_server(&state.effective_config, server)?;
            (
                config.request_timeout_ms.map(Duration::from_millis),
                Duration::from_millis(config.bounded_request_timeout_ms()),
            )
        };
        let started = Instant::now();
        // The peer is taken before the first wait, so a drop during it can
        // still cancel the task; each poll refreshes it. An attach failure
        // here surfaces as the first poll's error.
        let peer = self.attach_peer(server).await.map(|attached| attached.peer().clone());
        let mut guard = CancelOnDrop {
            server: server.to_owned(),
            task_id: task_id.to_owned(),
            peer: peer.ok(),
            limit: get_limit,
            armed: true,
        };
        let mut interval = next_interval(server, task_id);
        loop {
            let mut wait = interval;
            if let Some(deadline) = deadline {
                let left = deadline.saturating_sub(started.elapsed());
                if left.is_zero() {
                    guard.disarm();
                    tracing::debug!(server = server, "MCP task still working at the request timeout");
                    let watch = task_watch::watch(self, server, task_id);
                    return Ok((
                        true,
                        format!("{} {}", still_working(server, task_id, deadline), watch.note()),
                    ));
                }
                wait = wait.min(left);
            }
            tokio::time::sleep(wait).await;
            match self
                .poll_once(server, task_id, get_limit, Some(&mut guard), false)
                .await
            {
                Ok(Polled::Working { poll_interval_ms, .. }) => interval = poll_interval(poll_interval_ms),
                Ok(Polled::Input(text)) => {
                    guard.disarm();
                    return Ok((true, text));
                }
                Ok(Polled::Ended(result)) => {
                    guard.disarm();
                    return result;
                }
                Err(error) => {
                    guard.disarm();
                    return Err(error.context(format!(
                        "polling MCP task {task_id} failed; the task was not cancelled, \
                         check it with mcp_call {}",
                        check_call(server, task_id, "get")
                    )));
                }
            }
        }
    }

    /// One `tasks/get` of `task_id`. The lifecycle guard and the session are
    /// held only for this request.
    async fn poll_once(
        &self,
        server: &str,
        task_id: &str,
        limit: Duration,
        guard: Option<&mut CancelOnDrop>,
        background: bool,
    ) -> anyhow::Result<Polled> {
        self.poll_claimed(server, task_id, limit, guard, background, false)
            .await
            .0
    }

    /// One poll for the watcher of a background task. The task's end is
    /// returned only when this poll removed its record; an input request is
    /// returned only once.
    pub(super) async fn watch_poll(&self, server: &str, task_id: &str) -> WatchStep {
        let limit = {
            let state = self.state.read();
            Self::resolve_server(&state.effective_config, server)
                .map(|config| Duration::from_millis(config.bounded_request_timeout_ms()))
        };
        let Ok(limit) = limit else {
            return if forget(server, task_id) {
                WatchStep::Ended(Err(anyhow!(
                    "MCP server '{server}' is no longer configured; task {task_id} was not checked further"
                )))
            } else {
                WatchStep::Released
            };
        };
        super::usage::note_background_poll(server);
        match self.poll_claimed(server, task_id, limit, None, true, true).await {
            (Ok(Polled::Working { poll_interval_ms, .. }), _) => WatchStep::Working(poll_interval(poll_interval_ms)),
            (Ok(Polled::Input(text)), _) => WatchStep::Input(text),
            (Ok(Polled::Ended(result)), true) => WatchStep::Ended(result),
            (Err(error), true) => WatchStep::Ended(Err(error)),
            (Ok(Polled::Ended(_)), false) => WatchStep::Released,
            (Err(_), false) => WatchStep::Retry,
        }
    }

    /// [`Self::poll_once`], plus whether this poll removed the task's record
    /// (it saw the end, or the server no longer knows the task). With
    /// `watcher`, an input request already given out is not given out again.
    async fn poll_claimed(
        &self,
        server: &str,
        task_id: &str,
        limit: Duration,
        guard: Option<&mut CancelOnDrop>,
        background: bool,
        watcher: bool,
    ) -> (anyhow::Result<Polled>, bool) {
        let attached = match self.attach_peer(server).await {
            Ok(attached) => attached,
            Err(error) => return (Err(error), false),
        };
        if let Some(guard) = guard {
            guard.peer = Some(attached.peer().clone());
        }
        let _trace = (!watcher).then(|| super::usage::scope_request(server, "tasks/get"));
        let result = request(
            &attached,
            server,
            limit,
            attached.peer().get_task(GetTaskParams::new(task_id)),
        )
        .await;
        drop(attached);
        let detailed = match result {
            Ok(result) => result.task,
            Err(error) => {
                let note = ttl_note(server, task_id);
                let claimed = forget_if_unknown(server, task_id, &error);
                return (
                    Err(error.context(format!("MCP tasks/get of task {task_id} failed{note}"))),
                    claimed,
                );
            }
        };
        let status = detailed.status();
        tracing::debug!(server = server, status = ?status, "MCP task polled");
        let claimed = if status.is_terminal() {
            forget(server, task_id)
        } else {
            remember(server, task_id, detailed.task.ttl_ms, detailed.task.poll_interval_ms);
            false
        };
        let polled = match detailed.payload {
            TaskPayload::InputRequired { ref input_requests }
                if !known_input(server, task_id, input_requests, watcher) =>
            {
                let kind = PendingKind::Task {
                    task_id: task_id.to_owned(),
                    background,
                };
                match input_required::issue_requests(kind, server, input_requests.clone()) {
                    Ok(text) => {
                        note_issued(server, task_id, input_requests);
                        Polled::Input(text)
                    }
                    Err(error) => return (Err(error), claimed),
                }
            }
            TaskPayload::Completed { result } => Polled::Ended(render_completed(result)),
            TaskPayload::Failed { error } => Polled::Ended(Err(failed(
                server,
                task_id,
                detailed.task.status_message.as_deref(),
                &error,
            ))),
            TaskPayload::Cancelled => Polled::Ended(Err(anyhow!(
                "MCP task {task_id} on server '{server}': task cancelled by the server"
            ))),
            _ => Polled::Working {
                status: if status == TaskStatus::InputRequired {
                    "input_required"
                } else {
                    "working"
                },
                message: detailed.task.status_message,
                poll_interval_ms: detailed.task.poll_interval_ms,
            },
        };
        (Ok(polled), claimed)
    }

    /// Serve `task` for the root `mcp_call` tool: `op=get` reports a task's
    /// state or result, `op=cancel` sends `tasks/cancel`.
    pub(super) async fn execute_task_action(&self, args: &Value) -> anyhow::Result<ToolResult> {
        Ok(match self.task_action(args).await {
            Ok((success, output)) => ToolResult {
                success,
                output,
                error: None,
            },
            // A transport error can quote the server URL; redact it as the
            // call path does.
            Err(err) => ToolResult {
                success: false,
                output: String::new(),
                error: Some(crate::security::redaction::redact_provider_text(&format!("{err:#}"))),
            },
        })
    }

    async fn task_action(&self, args: &Value) -> anyhow::Result<(bool, String)> {
        let field = |name: &str| {
            args.get(name)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("Missing '{name}' parameter"))
        };
        let server = field("server")?;
        let task_id = field("task_id")?;
        let op = args.get("op").and_then(Value::as_str).unwrap_or("get");
        self.refresh_runtime_state(false).await;
        let limit = {
            let state = self.state.read();
            Duration::from_millis(Self::resolve_server(&state.effective_config, server)?.bounded_request_timeout_ms())
        };
        match op {
            "get" => match self.poll_once(server, task_id, limit, None, true).await? {
                Polled::Working { status, message, .. } => {
                    Ok((true, status_text(server, task_id, status, message.as_deref())))
                }
                Polled::Input(text) => Ok((true, text)),
                Polled::Ended(result) => result,
            },
            // Cancelling stops a call that was already authorized; it takes
            // no read-only check.
            "cancel" => {
                let attached = self.attach_peer(server).await?;
                let _trace = super::usage::scope_request(server, "tasks/cancel");
                request(
                    &attached,
                    server,
                    limit,
                    attached.peer().cancel_task(CancelTaskParams::new(task_id)),
                )
                .await?;
                tracing::debug!(server = server, "MCP task cancel requested");
                Ok((
                    true,
                    json!({
                        "server": server,
                        "task_id": task_id,
                        "status": "cancel requested",
                        "check": check_call(server, task_id, "get"),
                    })
                    .to_string(),
                ))
            }
            other => bail!("Unknown task op '{other}'; use 'get' or 'cancel'"),
        }
    }

    /// After `respond` answered a task's input through `tasks/update`: wait
    /// for the task again (inline) or report that it continues (background).
    pub(super) async fn resume_task(
        &self,
        server: &str,
        task_id: &str,
        background: bool,
    ) -> anyhow::Result<(bool, String)> {
        if background {
            return Ok((true, status_text(server, task_id, "working", Some("input sent"))));
        }
        self.await_task(server, task_id).await
    }
}

/// Run one task request under `limit`, resetting the session when the
/// transport is gone or stuck, as the other request paths do.
async fn request<T, F>(attached: &AttachedPeer<'_>, server: &str, limit: Duration, request: F) -> anyhow::Result<T>
where
    F: std::future::Future<Output = Result<T, ServiceError>>,
{
    match within(Some(limit), request).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) => {
            resources::reset_after_failure(attached, &error).await;
            Err(resources::request_error(server, attached, error.into()))
        }
        Err(_) => {
            resources::reset_attached(attached).await;
            bail!(
                "MCP task request timed out after {} ms; the session was reset",
                limit.as_millis()
            )
        }
    }
}

/// A server that answers a task request with a JSON-RPC error no longer
/// serves that task: drop the record; `true` when this call removed it.
fn forget_if_unknown(server: &str, task_id: &str, error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<ServiceError>(), Some(ServiceError::McpError(_))) && forget(server, task_id)
}

fn render_completed(result: JsonObject) -> anyhow::Result<(bool, String)> {
    let result = CallToolResult::deserialize(Value::Object(result))
        .map_err(|error| anyhow!("MCP task result could not be read: {error}"))?;
    Ok(render_call_result(&result))
}

fn failed(server: &str, task_id: &str, status_message: Option<&str>, error: &JsonObject) -> anyhow::Error {
    let message = status_message
        .or_else(|| error.get("message").and_then(Value::as_str))
        .unwrap_or("no error message");
    anyhow!("MCP task {task_id} on server '{server}' failed: {message}")
}

/// The `mcp_call` arguments that check or cancel a task.
fn check_call(server: &str, task_id: &str, op: &str) -> Value {
    json!({"action": "task", "server": server, "task_id": task_id, "op": op})
}

/// The state of a task that has not ended, as JSON text for the model.
fn status_text(server: &str, task_id: &str, status: &str, message: Option<&str>) -> String {
    status_value(server, task_id, status, message).to_string()
}

/// The state of a task that has not ended, as a JSON object.
fn status_value(server: &str, task_id: &str, status: &str, message: Option<&str>) -> Value {
    let mut value = json!({
        "server": server,
        "task_id": task_id,
        "status": status,
        "check": check_call(server, task_id, "get"),
        "cancel": check_call(server, task_id, "cancel"),
    });
    if let (Some(message), Some(object)) = (message, value.as_object_mut()) {
        object.insert("status_message".to_owned(), Value::String(message.to_owned()));
    }
    value
}

fn still_working(server: &str, task_id: &str, waited: Duration) -> String {
    format!(
        "task still working; task_id {task_id}; MCP server '{server}' did not finish it within the configured \
         request_timeout_ms of {} ms. The task was not cancelled; check it with mcp_call {}",
        waited.as_millis(),
        check_call(server, task_id, "get")
    )
}
