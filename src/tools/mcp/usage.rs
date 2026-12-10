//! Process-wide MCP usage: one payload-free log line per MCP request and
//! durable counters per server, method and tool.
//!
//! The transport wrapper (`usage_transport.rs`) reports every request it sees
//! here. Each request is closed by its response, its cancellation or the end
//! of its connection; the close writes one `mcp.request` line (target
//! `mcp_usage`) and adds to the counters.
//!
//! - Lines and counters carry ids, names, classes, durations and counts only:
//!   never arguments, results, `requestState`, resource contents or secrets.
//!   An HTTP session id appears only as a 12-hex SHA-256 prefix.
//! - Counting never refuses, delays or limits a request.
//! - Memory is bounded without a cap: method keys are the methods rmcp knows
//!   plus `other`, tool keys are the names the server listed plus `unlisted`,
//!   and the pending map holds only live requests.
//! - Once a workspace is attached (`attach_workspace`), counters persist
//!   across restarts in `<workspace_dir>/memory/mcp-usage.json`.

use super::input_required::InputRequiredSignal;
use super::tasks::TaskSignal;
use super::usage_persist::{self, PERSIST_VERSION, PersistedServerUsage, PersistedUsage};
use chrono::{DateTime, SecondsFormat, Utc};
use parking_lot::Mutex;
use rmcp::model::RequestId;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// Names longer than this many bytes are shortened in log lines.
const MAX_LABEL_BYTES: usize = 96;
/// Hex characters of the SHA-256 prefix that stands for an HTTP session id.
const SESSION_HASH_HEX: usize = 12;
/// The method and notification key for anything rmcp does not know.
const OTHER: &str = "other";

/// The HTTP session id of one connection, held only as its hash prefix.
pub(super) type SessionCell = Arc<Mutex<Option<String>>>;

/// The result class of one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Class {
    Ok,
    ToolError,
    ProtocolError,
    TransportError,
    Cancelled,
    InputRequired,
    Task,
}

impl Class {
    const ALL: [Self; 7] = [
        Self::Ok,
        Self::ToolError,
        Self::ProtocolError,
        Self::TransportError,
        Self::Cancelled,
        Self::InputRequired,
        Self::Task,
    ];

    const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::ToolError => "tool_error",
            Self::ProtocolError => "protocol_error",
            Self::TransportError => "transport_error",
            Self::Cancelled => "cancelled",
            Self::InputRequired => "input_required",
            Self::Task => "task",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Why a request closed as `transport_error`.
#[derive(Debug, Clone, Copy)]
enum Reason {
    Closed,
    Send,
}

impl Reason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Send => "send",
        }
    }
}

/// Who sent a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dir {
    Out,
    In,
}

impl Dir {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Out => "out",
            Self::In => "in",
        }
    }
}

/// One request the wrapper saw leave (or arrive), before its classes are known.
pub(super) struct Outgoing<'a> {
    pub(super) id: &'a RequestId,
    /// The method name as on the wire.
    pub(super) method: &'a str,
    /// Whether rmcp knows the method; an unknown one is counted as `other`.
    pub(super) known: bool,
    /// The tool name of a `tools/call`.
    pub(super) tool: Option<&'a str>,
    pub(super) listen: bool,
}

/// Calls, one count per class, total duration and last use.
#[derive(Debug, Default, Clone)]
pub(super) struct Stats {
    pub(super) calls: u64,
    classes: [u64; 7],
    pub(super) total_ms: u64,
    pub(super) last_used_at: Option<DateTime<Utc>>,
}

impl Stats {
    pub(super) const fn from_counts(
        calls: u64,
        classes: [u64; 7],
        total_ms: u64,
        last_used_at: Option<DateTime<Utc>>,
    ) -> Self {
        Self {
            calls,
            classes,
            total_ms,
            last_used_at,
        }
    }

    pub(super) fn class_count(&self, class: Class) -> u64 {
        self.classes.get(class.index()).copied().unwrap_or_default()
    }

    fn add(&mut self, class: Class, duration_ms: u64, at: DateTime<Utc>) {
        self.calls = self.calls.saturating_add(1);
        if let Some(count) = self.classes.get_mut(class.index()) {
            *count = count.saturating_add(1);
        }
        self.total_ms = self.total_ms.saturating_add(duration_ms);
        self.last_used_at = Some(self.last_used_at.map_or(at, |last| last.max(at)));
    }

    fn merge(&mut self, other: &Self) {
        self.calls = self.calls.saturating_add(other.calls);
        for (dst, src) in self.classes.iter_mut().zip(other.classes.iter()) {
            *dst = dst.saturating_add(*src);
        }
        self.total_ms = self.total_ms.saturating_add(other.total_ms);
        self.last_used_at = match (self.last_used_at, other.last_used_at) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
    }

    fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("calls".to_owned(), json!(self.calls));
        for class in Class::ALL {
            object.insert(class.as_str().to_owned(), json!(self.class_count(class)));
        }
        object.insert("total_ms".to_owned(), json!(self.total_ms));
        object.insert("last_used_at".to_owned(), json!(self.last_used_at.map(rfc3339)));
        Value::Object(object)
    }
}

/// The counters of one configured server, keyed by its exact name.
#[derive(Debug, Default, Clone)]
pub(super) struct ServerUsage {
    pub(super) connects: u64,
    pub(super) last_protocol: Option<String>,
    pub(super) last_session: Option<String>,
    pub(super) listen_opens: u64,
    pub(super) late_responses: u64,
    pub(super) background_polls: u64,
    pub(super) notifications_in: BTreeMap<String, u64>,
    pub(super) methods: BTreeMap<String, Stats>,
    pub(super) tools: BTreeMap<String, Stats>,
    pub(super) unlisted: Stats,
    /// Every tool name this server has listed; a call to another name is
    /// counted under `unlisted`.
    pub(super) listed: BTreeSet<String>,
}

impl ServerUsage {
    fn merge(&mut self, other: Self) {
        self.connects = self.connects.saturating_add(other.connects);
        if self.last_protocol.is_none() {
            self.last_protocol = other.last_protocol;
        }
        if self.last_session.is_none() {
            self.last_session = other.last_session;
        }
        self.listen_opens = self.listen_opens.saturating_add(other.listen_opens);
        self.late_responses = self.late_responses.saturating_add(other.late_responses);
        self.background_polls = self.background_polls.saturating_add(other.background_polls);
        for (method, count) in other.notifications_in {
            let entry = self.notifications_in.entry(method).or_default();
            *entry = entry.saturating_add(count);
        }
        for (method, stats) in other.methods {
            self.methods.entry(method).or_default().merge(&stats);
        }
        for (tool, stats) in other.tools {
            self.tools.entry(tool).or_default().merge(&stats);
        }
        self.unlisted.merge(&other.unlisted);
        self.listed.extend(other.listed);
    }
}

/// Caller provenance captured on the task issuing an MCP request, carried
/// across rmcp's spawned service task to [`request_out`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct RequestProvenance {
    operation_id: Option<String>,
    run_id: Option<String>,
}

impl RequestProvenance {
    fn current() -> Option<Self> {
        let provenance = crate::memory::write_provenance::installed()?;
        Some(Self {
            operation_id: provenance.operation_id().map(str::to_owned),
            run_id: Some(provenance.run_id().to_owned()),
        })
    }
}

/// Queued caller provenance waiting for rmcp's spawned service loop to send
/// the matching request over [`super::usage_transport::ObservedTransport`].
struct QueuedProvenance {
    ticket: u64,
    server: String,
    method: &'static str,
    tool: Option<String>,
    consume_once: bool,
    provenance: RequestProvenance,
}

/// RAII guard that binds the caller's `(operation_id, run_id)` provenance to
/// an outgoing MCP request across rmcp's channel boundary and removes any
/// unconsumed entry if the request ends before reaching the transport.
pub(super) struct CallTraceGuard {
    ticket: Option<u64>,
}

impl Drop for CallTraceGuard {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket.take() {
            let mut registry = REGISTRY.lock();
            registry.pending_traces.retain(|entry| entry.ticket != ticket);
        }
    }
}

/// One live request.
struct Pending {
    method: String,
    known: bool,
    tool: Option<String>,
    listen: bool,
    dir: Dir,
    started: Instant,
    started_at: DateTime<Utc>,
    operation_id: Option<String>,
    run_id: Option<String>,
}

/// One live connection.
struct Connection {
    server: Arc<str>,
    session: Option<SessionCell>,
    protocol: Option<String>,
    out: HashMap<RequestId, Pending>,
    inbound: HashMap<RequestId, Pending>,
}

impl Connection {
    fn session_hash(&self) -> Option<String> {
        self.session.as_ref().and_then(|cell| cell.lock().clone())
    }
}

struct Registry {
    since: DateTime<Utc>,
    attached_path: Option<PathBuf>,
    revision: u64,
    next_connection: u64,
    next_trace_ticket: u64,
    connections: HashMap<u64, Connection>,
    servers: BTreeMap<String, ServerUsage>,
    pending_traces: VecDeque<QueuedProvenance>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| {
    Mutex::new(Registry {
        since: Utc::now(),
        attached_path: None,
        revision: 0,
        next_connection: 0,
        next_trace_ticket: 0,
        connections: HashMap::new(),
        servers: BTreeMap::new(),
        pending_traces: VecDeque::new(),
    })
});

#[derive(Default)]
struct PersistCursor {
    path: Option<PathBuf>,
    revision: u64,
}

/// Serializes disk saves outside [`REGISTRY`]. Lock ordering is strictly
/// `PERSIST_STATE` -> `REGISTRY` (never the reverse), and `REGISTRY` is always
/// dropped before any filesystem I/O.
static PERSIST_STATE: LazyLock<Mutex<PersistCursor>> = LazyLock::new(|| Mutex::new(PersistCursor::default()));

/// A closed request, logged after the registry lock is released.
struct Closed {
    server: Arc<str>,
    pending: Pending,
    id: RequestId,
    session: Option<String>,
    protocol: Option<String>,
    duration_ms: u64,
    class: Class,
    reason: Option<Reason>,
}

fn rfc3339(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn hex_prefix(raw: &[u8], len: usize) -> String {
    let digest = hex::encode(Sha256::digest(raw));
    digest.get(..len).map_or_else(|| digest.clone(), str::to_owned)
}

/// The 12-hex SHA-256 prefix that stands for an opaque server value (a
/// `requestState`) in log lines; the same digest as [`session_hash`].
pub(super) fn opaque_hash(raw: &str) -> String {
    hex_prefix(raw.as_bytes(), SESSION_HASH_HEX)
}

/// The 12-hex SHA-256 prefix that stands for an HTTP session id in lines and
/// read-outs. Matches `printf %s "$id" | shasum -a 256 | cut -c1-12`.
pub(super) fn session_hash(raw: &str) -> String {
    hex_prefix(raw.as_bytes(), SESSION_HASH_HEX)
}

/// A fresh, empty session cell for one HTTP connection.
pub(super) fn session_cell() -> SessionCell {
    Arc::new(Mutex::new(None))
}

/// A name as it appears in a log line: names over 96 bytes keep their first
/// 96 bytes (cut on a character boundary) plus `~` and 8 hex of their SHA-256.
/// Lines print it with `Debug`, so quotes and control characters are escaped.
pub(super) fn label(name: &str) -> String {
    if name.len() <= MAX_LABEL_BYTES {
        return name.to_owned();
    }
    let cut = name.floor_char_boundary(MAX_LABEL_BYTES);
    format!(
        "{}~{}",
        name.get(..cut).unwrap_or_default(),
        hex_prefix(name.as_bytes(), 8)
    )
}

fn id_text(id: &RequestId) -> String {
    label(&id.clone().into_json_value().to_string())
}

fn or_dash(value: Option<&str>) -> &str {
    value.unwrap_or("-")
}

fn log_closed(closed: &Closed) {
    let listen_id = closed.pending.listen.then(|| id_text(&closed.id));
    let tool = closed.pending.tool.as_deref().map(label);
    tracing::info!(
        target: "mcp_usage",
        server = ?label(&closed.server),
        method = ?label(&closed.pending.method),
        request_id = %id_text(&closed.id),
        dir = closed.pending.dir.as_str(),
        listen_id = or_dash(listen_id.as_deref()),
        tool = %tool.as_ref().map_or_else(|| "-".to_owned(), |tool| format!("{tool:?}")),
        operation_id = or_dash(closed.pending.operation_id.as_deref()),
        run_id = or_dash(closed.pending.run_id.as_deref()),
        session = or_dash(closed.session.as_deref()),
        protocol = or_dash(closed.protocol.as_deref()),
        started_at = %rfc3339(closed.pending.started_at),
        duration_ms = closed.duration_ms,
        class = closed.class.as_str(),
        reason = closed.reason.map_or("-", Reason::as_str),
        "mcp.request"
    );
}

/// The facts of a connection a closed request is logged with.
struct Facts {
    server: Arc<str>,
    session: Option<String>,
    protocol: Option<String>,
}

impl Connection {
    fn facts(&self) -> Facts {
        Facts {
            server: Arc::clone(&self.server),
            session: self.session_hash(),
            protocol: self.protocol.clone(),
        }
    }
}

impl Registry {
    const fn mark_dirty(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }

    fn server(&mut self, name: &str) -> &mut ServerUsage {
        self.servers.entry(name.to_owned()).or_default()
    }

    fn take_provenance(&mut self, server: &str, method: &str, tool: Option<&str>) -> Option<RequestProvenance> {
        let position = self
            .pending_traces
            .iter()
            .position(|entry| entry.server == server && entry.method == method && entry.tool.as_deref() == tool)?;
        if self
            .pending_traces
            .get(position)
            .is_some_and(|entry| entry.consume_once)
        {
            self.pending_traces.remove(position).map(|entry| entry.provenance)
        } else {
            self.pending_traces.get(position).map(|entry| entry.provenance.clone())
        }
    }

    fn persisted_snapshot(&self) -> Option<(PathBuf, u64, PersistedUsage)> {
        let path = self.attached_path.clone()?;
        let servers = self
            .servers
            .iter()
            .map(|(name, usage)| (name.clone(), PersistedServerUsage::from_usage(usage)))
            .collect();
        Some((
            path,
            self.revision,
            PersistedUsage {
                version: PERSIST_VERSION,
                since: self.since,
                servers,
            },
        ))
    }

    fn apply_persisted(&mut self, persisted: PersistedUsage) {
        if self.servers.is_empty() {
            self.since = persisted.since;
        } else {
            self.since = self.since.min(persisted.since);
        }
        for (name, usage) in persisted.servers {
            self.servers.entry(name).or_default().merge(usage.into_usage());
        }
    }

    /// Close `pending` of `connection` with `class` and count it.
    fn close(&mut self, connection: u64, id: RequestId, pending: Pending, class: Class) -> Option<Closed> {
        let facts = self.connections.get(&connection)?.facts();
        Some(self.count(facts, id, pending, class, None))
    }

    fn count(&mut self, facts: Facts, id: RequestId, pending: Pending, class: Class, reason: Option<Reason>) -> Closed {
        let duration_ms = millis(pending.started.elapsed());
        let now = Utc::now();
        let usage = self.server(&facts.server);
        let method_key = if pending.known { pending.method.as_str() } else { OTHER };
        usage
            .methods
            .entry(method_key.to_owned())
            .or_default()
            .add(class, duration_ms, now);
        if let Some(tool) = pending.tool.as_deref() {
            if usage.listed.contains(tool) {
                usage
                    .tools
                    .entry(tool.to_owned())
                    .or_default()
                    .add(class, duration_ms, now);
            } else {
                usage.unlisted.add(class, duration_ms, now);
            }
        }
        self.mark_dirty();
        Closed {
            server: facts.server,
            pending,
            id,
            session: facts.session,
            protocol: facts.protocol,
            duration_ms,
            class,
            reason,
        }
    }

    /// Remove `connection` and close every request still open on it.
    fn drop_connection(&mut self, connection: u64) -> Vec<Closed> {
        let Some(conn) = self.connections.remove(&connection) else {
            return Vec::new();
        };
        let facts = conn.facts();
        conn.out
            .into_iter()
            .chain(conn.inbound)
            .map(|(id, pending)| {
                let facts = Facts {
                    server: Arc::clone(&facts.server),
                    session: facts.session.clone(),
                    protocol: facts.protocol.clone(),
                };
                self.count(facts, id, pending, Class::TransportError, Some(Reason::Closed))
            })
            .collect()
    }
}

fn persist_current() {
    let mut cursor = PERSIST_STATE.lock();
    let snapshot = {
        let registry = REGISTRY.lock();
        let Some(path) = registry.attached_path.as_ref() else {
            return;
        };
        if cursor.path.as_deref() == Some(path.as_path()) && cursor.revision >= registry.revision {
            return;
        }
        registry.persisted_snapshot()
    };
    if let Some((path, revision, data)) = snapshot
        && usage_persist::write_usage(&path, &data)
    {
        cursor.path = Some(path);
        cursor.revision = revision;
    }
}

/// Attach `<workspace_dir>/memory/mcp-usage.json` as the durable backing store
/// for MCP usage counters.
///
/// Idempotent when called repeatedly for the same workspace path. When
/// switching to a different workspace path (for example across isolated test
/// workspaces), replaces the in-memory server counters with the newly attached
/// workspace's persisted snapshot so workspaces never pollute each other.
pub(super) fn attach_workspace(workspace_dir: &Path) {
    if workspace_dir.as_os_str().is_empty() {
        return;
    }
    let path = usage_persist::usage_file_path(workspace_dir);
    {
        let registry = REGISTRY.lock();
        if registry.attached_path.as_ref() == Some(&path) {
            return;
        }
    }
    let loaded = usage_persist::read_usage(&path);
    let mut registry = REGISTRY.lock();
    if registry.attached_path.as_ref() == Some(&path) {
        return;
    }
    let switching = registry.attached_path.is_some();
    registry.attached_path = Some(path);
    if switching {
        registry.servers.clear();
        registry.since = Utc::now();
    }
    if let Some(persisted) = loaded {
        registry.apply_persisted(persisted);
    }
}

fn push_trace(server: &str, method: &'static str, tool: Option<&str>, consume_once: bool) -> CallTraceGuard {
    let Some(provenance) = RequestProvenance::current() else {
        return CallTraceGuard { ticket: None };
    };
    let mut registry = REGISTRY.lock();
    let ticket = registry.next_trace_ticket;
    registry.next_trace_ticket = ticket.wrapping_add(1);
    registry.pending_traces.push_back(QueuedProvenance {
        ticket,
        server: server.to_owned(),
        method,
        tool: tool.map(str::to_owned),
        consume_once,
        provenance,
    });
    CallTraceGuard { ticket: Some(ticket) }
}

/// Carry the current task's `(operation_id, run_id)` provenance across rmcp's
/// spawned service loop for one `tools/call` on `server` / `tool`.
pub(super) fn scope_tool_call(server: &str, tool: &str) -> CallTraceGuard {
    push_trace(server, "tools/call", Some(tool), true)
}

/// Carry the current task's `(operation_id, run_id)` provenance across rmcp's
/// spawned service loop for one single-request MCP method on `server`.
pub(super) fn scope_request(server: &str, method: &'static str) -> CallTraceGuard {
    push_trace(server, method, None, true)
}

/// Carry the current task's `(operation_id, run_id)` provenance across rmcp's
/// spawned service loop for a paginated MCP listing (`tools/list`,
/// `resources/list`, `resources/templates/list`) on `server`.
pub(super) fn scope_paginated_request(server: &str, method: &'static str) -> CallTraceGuard {
    push_trace(server, method, None, false)
}

fn log_all(closed: &[Closed]) {
    for closed in closed {
        log_closed(closed);
    }
}

/// Register a new connection to `server`; the returned key names it in every
/// later report.
pub(super) fn open_connection(server: &str, session: Option<SessionCell>) -> u64 {
    let mut registry = REGISTRY.lock();
    let key = registry.next_connection;
    registry.next_connection = key.wrapping_add(1);
    registry.connections.insert(
        key,
        Connection {
            server: Arc::from(server),
            session,
            protocol: None,
            out: HashMap::new(),
            inbound: HashMap::new(),
        },
    );
    key
}

/// The connection ended (stream end, close or drop): every open request
/// closes as `transport_error` with reason `closed`. Idempotent.
pub(super) fn close_connection(connection: u64) {
    let closed = REGISTRY.lock().drop_connection(connection);
    log_all(&closed);
    if !closed.is_empty() {
        persist_current();
    }
}

/// A request left PRX. A `subscriptions/listen` also logs `mcp.listen.open`.
pub(super) fn request_out(connection: u64, request: &Outgoing<'_>) {
    let started_at = Utc::now();
    let listen_line = {
        let mut registry = REGISTRY.lock();
        let Some(server) = registry
            .connections
            .get(&connection)
            .map(|conn| Arc::clone(&conn.server))
        else {
            return;
        };
        let provenance = registry
            .take_provenance(&server, request.method, request.tool)
            .or_else(RequestProvenance::current);
        let (operation_id, run_id) = match provenance {
            Some(provenance) => (provenance.operation_id, provenance.run_id),
            None => (None, None),
        };
        let Some(conn) = registry.connections.get_mut(&connection) else {
            return;
        };
        conn.out.insert(
            request.id.clone(),
            Pending {
                method: request.method.to_owned(),
                known: request.known,
                tool: request.tool.map(str::to_owned),
                listen: request.listen,
                dir: Dir::Out,
                started: Instant::now(),
                started_at,
                operation_id,
                run_id,
            },
        );
        if request.listen {
            let line = (Arc::clone(&conn.server), conn.session_hash(), conn.protocol.clone());
            let usage = registry.server(&line.0);
            usage.listen_opens = usage.listen_opens.saturating_add(1);
            registry.mark_dirty();
            Some(line)
        } else {
            None
        }
    };
    if let Some((server, session, protocol)) = listen_line {
        tracing::info!(
            target: "mcp_usage",
            server = ?label(&server),
            listen_id = %id_text(request.id),
            session = or_dash(session.as_deref()),
            protocol = or_dash(protocol.as_deref()),
            started_at = %rfc3339(started_at),
            "mcp.listen.open"
        );
        persist_current();
    }
}

fn close_out_locked(
    registry: &mut Registry,
    connection: u64,
    id: &RequestId,
    class: Class,
    reason: Option<Reason>,
    late: bool,
) -> (Option<Closed>, bool) {
    let Some(conn) = registry.connections.get_mut(&connection) else {
        return (None, false);
    };
    match conn.out.remove(id) {
        Some(pending) => {
            let facts = conn.facts();
            (Some(registry.count(facts, id.clone(), pending, class, reason)), true)
        }
        None => {
            if late {
                let server = Arc::clone(&conn.server);
                let usage = registry.server(&server);
                usage.late_responses = usage.late_responses.saturating_add(1);
                registry.mark_dirty();
                (None, true)
            } else {
                (None, false)
            }
        }
    }
}

/// Close an outbound request `id` with `class`; an id that is not pending is
/// a late response (`late` true) or ignored.
fn close_out(connection: u64, id: &RequestId, class: Class, reason: Option<Reason>, late: bool) {
    let (closed, dirty) = {
        let mut registry = REGISTRY.lock();
        close_out_locked(&mut registry, connection, id, class, reason, late)
    };
    if let Some(closed) = closed {
        log_closed(&closed);
    }
    if dirty {
        persist_current();
    }
}

/// Writing request `id` failed.
pub(super) fn send_failed(connection: u64, id: &RequestId) {
    close_out(connection, id, Class::TransportError, Some(Reason::Send), false);
}

/// PRX sent `notifications/cancelled` for `id`.
pub(super) fn cancelled_out(connection: u64, id: &RequestId) {
    close_out(connection, id, Class::Cancelled, None, false);
}

/// A response or a JSON-RPC error with an id arrived. `listed` holds the tool
/// names of a `tools/list` answer; `protocol` the version a start answer named.
pub(super) fn response_in(
    connection: u64,
    id: &RequestId,
    class: Class,
    listed: Option<Vec<String>>,
    protocol: Option<String>,
) {
    let (closed, dirty) = {
        let mut registry = REGISTRY.lock();
        let Some(conn) = registry.connections.get_mut(&connection) else {
            return;
        };
        if let Some(protocol) = protocol {
            conn.protocol = Some(protocol);
        }
        let mut listed_dirty = false;
        if let Some(listed) = listed {
            let server = Arc::clone(&conn.server);
            let usage = registry.server(&server);
            let before = usage.listed.len();
            usage.listed.extend(listed);
            if usage.listed.len() != before {
                listed_dirty = true;
                registry.mark_dirty();
            }
        }
        let (closed, close_dirty) = close_out_locked(&mut registry, connection, id, class, None, true);
        (closed, listed_dirty || close_dirty)
    };
    if let Some(closed) = closed {
        log_closed(&closed);
    }
    if dirty {
        persist_current();
    }
}

/// The server sent a request to PRX (elicitation, ping, ...).
pub(super) fn request_in(connection: u64, id: &RequestId, method: &str, known: bool) {
    let mut registry = REGISTRY.lock();
    if let Some(conn) = registry.connections.get_mut(&connection) {
        conn.inbound.insert(
            id.clone(),
            Pending {
                method: method.to_owned(),
                known,
                tool: None,
                listen: false,
                dir: Dir::In,
                started: Instant::now(),
                started_at: Utc::now(),
                operation_id: None,
                run_id: None,
            },
        );
    }
}

/// PRX answered (or cancelled) the server's request `id`.
pub(super) fn reply_out(connection: u64, id: &RequestId, class: Class) {
    let closed = {
        let mut registry = REGISTRY.lock();
        let Some(pending) = registry
            .connections
            .get_mut(&connection)
            .and_then(|conn| conn.inbound.remove(id))
        else {
            return;
        };
        registry.close(connection, id.clone(), pending, class)
    };
    if let Some(closed) = closed {
        log_closed(&closed);
        persist_current();
    }
}

/// A notification arrived. `method` is `None` for one rmcp does not know.
/// A `notifications/cancelled` from the server closes the listen or the
/// server's own request it names.
pub(super) fn notification_in(connection: u64, method: Option<&str>, cancelled: Option<&RequestId>) {
    let received_at = Utc::now();
    let (closed, notify_server) = {
        let mut registry = REGISTRY.lock();
        let Some(conn) = registry.connections.get_mut(&connection) else {
            return;
        };
        let target = cancelled.and_then(|id| {
            if conn.out.get(id).is_some_and(|pending| pending.listen) {
                conn.out.remove(id).map(|pending| (id.clone(), pending))
            } else {
                conn.inbound.remove(id).map(|pending| (id.clone(), pending))
            }
        });
        let server = Arc::clone(&conn.server);
        let usage = registry.server(&server);
        let count = usage
            .notifications_in
            .entry(method.unwrap_or(OTHER).to_owned())
            .or_default();
        *count = count.saturating_add(1);
        registry.mark_dirty();
        let closed = target.and_then(|(id, pending)| registry.close(connection, id, pending, Class::Cancelled));
        (closed, server)
    };
    tracing::info!(
        target: "mcp_usage",
        server = ?label(&notify_server),
        method = method.unwrap_or(OTHER),
        received_at = %rfc3339(received_at),
        "mcp.notify"
    );
    if let Some(closed) = closed {
        log_closed(&closed);
    }
    persist_current();
}

/// A connection finished its start; logs `mcp.connect` and counts it.
pub(super) fn connected(connection: u64, transport: &str, protocol: &str, era: &str, connect: Duration) {
    let line = {
        let mut registry = REGISTRY.lock();
        let Some(conn) = registry.connections.get_mut(&connection) else {
            return;
        };
        conn.protocol = Some(protocol.to_owned());
        let (server, session) = (Arc::clone(&conn.server), conn.session_hash());
        let usage = registry.server(&server);
        usage.connects = usage.connects.saturating_add(1);
        usage.last_protocol = Some(protocol.to_owned());
        usage.last_session.clone_from(&session);
        registry.mark_dirty();
        (server, session)
    };
    tracing::info!(
        target: "mcp_usage",
        server = ?label(&line.0),
        transport = transport,
        client = concat!("openprx/", env!("CARGO_PKG_VERSION")),
        protocol = protocol,
        era = era,
        session = or_dash(line.1.as_deref()),
        connect_ms = millis(connect),
        "mcp.connect"
    );
    persist_current();
}

/// The background task watcher polled a task of `server` (`tasks/get`
/// without a turn or call behind it).
pub(super) fn note_background_poll(server: &str) {
    {
        let mut registry = REGISTRY.lock();
        let usage = registry.server(server);
        usage.background_polls = usage.background_polls.saturating_add(1);
        registry.mark_dirty();
    }
    persist_current();
}

/// The class of a finished model tool call, from what the call returned.
pub(super) fn call_class(result: &anyhow::Result<(bool, String)>) -> Class {
    match result {
        Ok((true, _)) => Class::Ok,
        Ok((false, _)) => Class::ToolError,
        Err(error) if error.downcast_ref::<InputRequiredSignal>().is_some() => Class::InputRequired,
        Err(error) if error.downcast_ref::<TaskSignal>().is_some() => Class::Task,
        Err(error) => match error.downcast_ref::<rmcp::service::ServiceError>() {
            Some(rmcp::service::ServiceError::McpError(_)) => Class::ProtocolError,
            Some(rmcp::service::ServiceError::Cancelled { .. } | rmcp::service::ServiceError::Timeout { .. }) => {
                Class::Cancelled
            }
            _ => Class::TransportError,
        },
    }
}

/// Log `mcp.call`: one model tool call on `server`, linked to the turn's
/// operation and run when a provenance is installed (`-` otherwise).
pub(super) fn log_call(server: &str, tool: &str, duration: Duration, class: Class) {
    let provenance = crate::memory::write_provenance::installed();
    let operation_id = provenance
        .as_ref()
        .and_then(|provenance| provenance.operation_id().map(str::to_owned));
    let run_id = provenance.as_ref().map(|provenance| provenance.run_id().to_owned());
    tracing::info!(
        target: "mcp_usage",
        server = ?label(server),
        tool = ?label(tool),
        operation_id = or_dash(operation_id.as_deref()),
        run_id = or_dash(run_id.as_deref()),
        duration_ms = millis(duration),
        class = class.as_str(),
        "mcp.call"
    );
}

/// Requests in flight (listens excluded: they stay open by design), the age
/// of the oldest in milliseconds, and the open listen ids of `server`.
fn live_view(registry: &Registry, server: &str) -> (u64, Option<u64>, Vec<Value>) {
    let mut in_flight: u64 = 0;
    let mut oldest: Option<u64> = None;
    let mut listens = Vec::new();
    for conn in registry.connections.values().filter(|conn| &*conn.server == server) {
        for (id, pending) in &conn.out {
            if pending.listen {
                listens.push(id.clone().into_json_value());
            } else {
                in_flight = in_flight.saturating_add(1);
                let age = millis(pending.started.elapsed());
                oldest = Some(oldest.map_or(age, |oldest| oldest.max(age)));
            }
        }
    }
    (in_flight, oldest, listens)
}

fn server_json(registry: &Registry, name: &str, usage: &ServerUsage) -> Value {
    let (in_flight, oldest_in_flight_ms, open_listens) = live_view(registry, name);
    let methods = usage
        .methods
        .iter()
        .map(|(method, stats)| (method.clone(), stats.to_json()))
        .collect::<Map<_, _>>();
    let tools = usage
        .tools
        .iter()
        .map(|(tool, stats)| (tool.clone(), stats.to_json()))
        .collect::<Map<_, _>>();
    json!({
        "connects": usage.connects,
        "last_protocol": usage.last_protocol,
        "last_session": usage.last_session,
        "in_flight": in_flight,
        "oldest_in_flight_ms": oldest_in_flight_ms,
        "open_listens": open_listens,
        "listen_opens": usage.listen_opens,
        "notifications_in": usage.notifications_in,
        "late_responses": usage.late_responses,
        "background_polls": usage.background_polls,
        "methods": methods,
        "tools": tools,
        "unlisted": usage.unlisted.to_json(),
    })
}

/// Add the live and watched task counts of `name` to its usage object. Read
/// after the registry lock is released, so no two of these locks nest.
fn with_tasks(name: &str, mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "tasks".to_owned(),
            json!({
                "live": super::tasks::live_count(name),
                "watched": super::task_watch::watched_count(name),
            }),
        );
    }
    value
}

/// The `usage` object of `mcp_call {"action":"status"}`: `since` and every
/// server with recorded usage (persisted plus current process).
pub(super) fn snapshot() -> Value {
    let (since, servers) = {
        let registry = REGISTRY.lock();
        let servers = registry
            .servers
            .iter()
            .map(|(name, usage)| (name.clone(), server_json(&registry, name, usage)))
            .collect::<Vec<_>>();
        (registry.since, servers)
    };
    let servers = servers
        .into_iter()
        .map(|(name, value)| {
            let value = with_tasks(&name, value);
            (name, value)
        })
        .collect::<Map<_, _>>();
    json!({ "since": rfc3339(since), "servers": servers })
}

impl super::McpTool {
    /// The cumulative usage counters of one server (persisted plus current
    /// process), the same object as under `usage.servers.<name>` of
    /// `mcp_call {"action":"status"}`, or `None` when the server has no
    /// recorded usage yet.
    #[must_use]
    pub fn server_usage(name: &str) -> Option<Value> {
        let value = {
            let registry = REGISTRY.lock();
            registry
                .servers
                .get(name)
                .map(|usage| server_json(&registry, name, usage))
        };
        value.map(|value| with_tasks(name, value))
    }
}
