//! Replay of earlier turns' tool work, and of the attachment a user message
//! carried when it was sent, from the durable log.
//!
//! Two kinds of row are read back, both written with role `tool` so the sync
//! stream never carries them:
//!
//! - `tool.call.recorded` / `tool.result.recorded` (see
//!   [`super::tool_rows`]): every call and result of a turn,
//!   paired by run, round and call id.
//! - `message.attachment.recorded` (written by [`super::tool_rows::append_attachment`]): the text
//!   put before and after a user message when it was sent (recalled memory and
//!   the date line), so a later turn replays the message with the same bytes.
//!
//! A turn's tool rounds are replayed in the provider-neutral form the turn loop
//! uses for in-turn rounds (an assistant envelope carrying `tool_calls`, then
//! one `tool` message per call), between the user message and the assistant
//! reply of the run that made them. A call without a stored result is paired
//! with a stub result; a result without a stored call is dropped. A turn that
//! was interrupted before its reply was stored is never replayed, except the
//! rounds of a child task's model segments: they are replayed as the task's
//! own, in input order, whether or not the task stored a reply
//! ([`ReplayLog::expand_turns`]).
//!
//! When the request would be over its budget, the oldest replayed results are
//! replaced by a one-line stub before anything else gives way
//! ([`History::fit`]). The stored rows are never touched.

use super::tool_rows::{ATTACHMENT_EVENT_TYPE, TOOL_CALL_EVENT_TYPE, TOOL_RESULT_EVENT_TYPE};
use crate::agent::context_budget::{PRE_TURN_FLUSH_THRESHOLD, plan_context_budget};
use crate::agent::history::build_native_assistant_history;
use crate::memory::{ConversationTurn, MemoryPrincipal, MessageEvent, SessionContextQuery};
use crate::providers::{ChatMessage, ToolCall};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Rows read per query (the store's own page cap).
const REPLAY_ROW_LIMIT: usize = 500;

/// What was put around a user message when it was sent.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Attachment {
    /// Text placed before the user's text (recalled memory). Sent with the live
    /// message only; never replayed on a later turn.
    #[serde(default)]
    pub prefix: String,
    /// Text placed after it (attached file text, the date line). Kept on replay.
    #[serde(default)]
    pub tail: String,
}

impl Attachment {
    /// The message as it was sent: `text` between the prefix and the tail.
    pub(crate) fn compose(&self, text: &str) -> String {
        format!("{}{text}{}", self.prefix, self.tail)
    }

    /// The message as a later turn replays it: `text` followed by the tail,
    /// without the prefix. Every replay and match site uses this one form.
    pub(crate) fn replayed(&self, text: &str) -> String {
        format!("{text}{}", self.tail)
    }
}

#[derive(Debug, Clone)]
struct StoredCall {
    call_id: String,
    tool: String,
    arguments: String,
}

#[derive(Debug, Clone)]
struct StoredResult {
    status: String,
    result_bytes: u64,
    document_id: Option<String>,
    content: String,
}

#[derive(Debug, Default)]
struct StoredRound {
    calls: BTreeMap<u64, StoredCall>,
    results: HashMap<String, StoredResult>,
}

/// One tool call of a run that a process stop cut off, as its replay's
/// restart notice lists it. The stored text is already redacted.
#[derive(Debug, Clone)]
pub(crate) struct InterruptedCall {
    pub(crate) name: String,
    pub(crate) arguments: String,
    pub(crate) has_result: bool,
}

/// The rows of one session that replay reads.
#[derive(Debug, Default)]
pub(crate) struct ReplayLog {
    /// Tool rounds by run id, in round order.
    rounds: HashMap<String, BTreeMap<u64, StoredRound>>,
    /// Attachments by the event id of the user message they belong to.
    attachments: HashMap<String, Attachment>,
    /// The run of each stored user or assistant message, by event id.
    run_of_event: HashMap<String, String>,
    /// The stored assistant replies, oldest first: text and run.
    assistant_runs: Vec<(String, String)>,
    /// The model segment runs of each child task run, in input order. A child
    /// segment's input row carries its own run (`child-segment:...`) and the
    /// task run as `task_run_id`; its tool rows are written under the segment
    /// run, while the task's reply is written under the task run.
    task_segments: HashMap<String, Vec<String>>,
    /// The task run of each segment run in `task_segments`.
    task_of_segment: HashMap<String, String>,
    /// Whether the tool-row or the message-row read came back full, so older
    /// rows of the session may not be in the log.
    window_full: bool,
}

pub(super) fn payload_of(event: &MessageEvent) -> Option<serde_json::Value> {
    event
        .raw_payload_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
}

pub(super) fn text(value: &serde_json::Value, key: &str) -> Option<String> {
    value.get(key).and_then(serde_json::Value::as_str).map(str::to_owned)
}

/// The task run a model segment's input row names (`task_run_id` of its
/// payload), when it names one other than the row's own run `run_id`.
pub(super) fn segment_task_run(event: &MessageEvent, run_id: &str) -> Option<String> {
    event
        .raw_payload_json
        .as_deref()
        .filter(|raw| raw.contains("task_run_id"))
        .and_then(|_| payload_of(event))
        .and_then(|payload| text(&payload, "task_run_id"))
        .filter(|task_run| task_run != run_id)
}

/// A call id as every provider accepts it: ASCII letters, digits, `_` and `-`.
fn wire_id(call_id: &str) -> String {
    let id: String = call_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if id.is_empty() { "call".to_owned() } else { id }
}

impl ReplayLog {
    /// Read the session's tool, attachment and message rows. A read that fails
    /// leaves the log empty, so the turn replays as it did before these rows.
    ///
    /// `replay_floor` is the log id of the oldest turn that will be replayed,
    /// when the caller knows its turns by log id. Attachments older than the tool
    /// window are paged back to the lower of it and the oldest user or assistant
    /// row read, and never fewer than the newest [`REPLAY_ROW_LIMIT`] of them.
    pub(super) async fn load(
        mem: &dyn crate::memory::Memory,
        principal: &MemoryPrincipal,
        replay_floor: Option<i64>,
    ) -> Self {
        Self::load_rows(mem, principal, true, replay_floor).await
    }

    /// As [`Self::load`] without the user and assistant rows: enough to build
    /// [`Self::replay_of_run`].
    pub(super) async fn load_tool_rows(mem: &dyn crate::memory::Memory, principal: &MemoryPrincipal) -> Self {
        Self::load_rows(mem, principal, false, None).await
    }

    async fn load_rows(
        mem: &dyn crate::memory::Memory,
        principal: &MemoryPrincipal,
        with_messages: bool,
        replay_floor: Option<i64>,
    ) -> Self {
        let query = |roles: &[&str]| SessionContextQuery {
            principal: principal.clone(),
            since_event_id: None,
            limit: REPLAY_ROW_LIMIT,
            include_roles: roles.iter().map(|role| (*role).to_owned()).collect(),
        };
        let tool_rows = mem.load_recent_session_context(query(&["tool"])).await;
        let message_rows = if with_messages {
            mem.load_recent_session_context(query(&["user", "assistant"])).await
        } else {
            Ok(Vec::new())
        };
        match (tool_rows, message_rows) {
            (Ok(mut tool_rows), Ok(message_rows)) => {
                // Attachment rows share the tool window with the calls and results
                // of many runs; a full window may have pushed older ones out, so
                // they are read on their own. They come oldest first and are all
                // older than the window, so they go in front: the newest
                // attachment of a message still wins.
                let window_full = tool_rows.len() >= REPLAY_ROW_LIMIT || message_rows.len() >= REPLAY_ROW_LIMIT;
                if with_messages && tool_rows.len() >= REPLAY_ROW_LIMIT {
                    // The oldest message row read also bounds the paging, so
                    // turns whose ids are not log ids (a display projection)
                    // still get at least what that row covers.
                    let message_floor = message_rows.iter().map(|event| event.id).min();
                    let replay_from = match (replay_floor, message_floor) {
                        (Some(turns), Some(messages)) => Some(turns.min(messages)),
                        (turns, messages) => turns.or(messages),
                    };
                    let mut rows = Self::attachment_rows_outside(mem, principal, &tool_rows, replay_from).await;
                    rows.append(&mut tool_rows);
                    tool_rows = rows;
                }
                let mut log = Self::from_rows(&tool_rows, &message_rows);
                log.window_full = window_full;
                log
            }
            (Err(error), _) | (_, Err(error)) => {
                tracing::warn!(
                    error = %crate::agent::diagnostics::error_class(&error),
                    "tool replay rows unavailable; history is replayed without them"
                );
                Self::default()
            }
        }
    }

    /// The attachment rows older than the tool window `tool_rows`, oldest
    /// first. Only attachment rows are read (`session_events_of_type_before`,
    /// pages of [`REPLAY_ROW_LIMIT`] rows, newest first, before the window).
    /// The first page is always read: it holds every row the newest
    /// [`REPLAY_ROW_LIMIT`] attachment rows of the session held outside the
    /// window. An attachment is written after its user message, so every
    /// attachment a replayed turn needs has a row id above `replay_from`, the
    /// oldest replayed turn (or the oldest message row read): further pages are
    /// read until one reaches it or the session starts. A backend without the
    /// read, or a failed page (an unreadable row of an encrypted scope among
    /// them), keeps what was read so far.
    async fn attachment_rows_outside(
        mem: &dyn crate::memory::Memory,
        principal: &MemoryPrincipal,
        tool_rows: &[MessageEvent],
        replay_from: Option<i64>,
    ) -> Vec<MessageEvent> {
        let (Some(session_key), Some(window_oldest)) = (
            principal.session_key.as_deref(),
            tool_rows.iter().map(|event| event.id).min(),
        ) else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        let mut before = window_oldest;
        loop {
            let page = match mem
                .session_events_of_type_before(principal, session_key, ATTACHMENT_EVENT_TYPE, before, REPLAY_ROW_LIMIT)
                .await
            {
                Ok(page) => page,
                Err(error) => {
                    if !error.is::<crate::memory::erasure::Unsupported>() {
                        tracing::warn!(
                            error = %crate::agent::diagnostics::error_class(&error),
                            "attachment replay rows unavailable; older attachments are replayed without their stored text"
                        );
                    }
                    break;
                }
            };
            let page_len = page.len();
            let Some(page_oldest) = page.iter().map(|event| event.id).min() else {
                break;
            };
            // A backend that ignored the cursor would page forever.
            if page_oldest >= before {
                break;
            }
            rows.extend(page);
            if page_len < REPLAY_ROW_LIMIT || replay_from.is_none_or(|floor| page_oldest <= floor) {
                break;
            }
            before = page_oldest;
        }
        rows.reverse();
        rows
    }

    fn from_rows(tool_rows: &[MessageEvent], message_rows: &[MessageEvent]) -> Self {
        let mut log = Self::default();
        let mut ordered: Vec<&MessageEvent> = message_rows.iter().collect();
        ordered.sort_by_key(|event| event.id);
        for event in ordered {
            if event.event_type == "message.created"
                && let Some(run_id) = &event.run_id
            {
                log.run_of_event.insert(event.event_id.clone(), run_id.clone());
                if event.role == "assistant" {
                    log.assistant_runs.push((event.content.clone(), run_id.clone()));
                }
                if event.role == "user" {
                    log.add_segment(event, run_id);
                }
            }
        }
        for event in tool_rows {
            let Some(payload) = payload_of(event) else { continue };
            match event.event_type.as_str() {
                TOOL_CALL_EVENT_TYPE => log.add_call(&payload),
                TOOL_RESULT_EVENT_TYPE => log.add_result(event, &payload),
                ATTACHMENT_EVENT_TYPE => {
                    if let Some(user_event_id) = text(&payload, "user_event_id") {
                        log.attachments.insert(
                            user_event_id,
                            Attachment {
                                prefix: text(&payload, "prefix").unwrap_or_default(),
                                tail: text(&payload, "tail").unwrap_or_default(),
                            },
                        );
                    }
                }
                _ => {}
            }
        }
        log.lend_woken_attachments(message_rows);
        log
    }

    /// The history replays a delivered mailbox message as its adoption row,
    /// while the woken turn stored its attachment under its own input row
    /// (the continuation input). An adoption row without an attachment of its
    /// own takes the attachment of its newest continuation that has one: the
    /// newest woken run is the one whose reply the history keeps.
    fn lend_woken_attachments(&mut self, message_rows: &[MessageEvent]) {
        for (adoption, inputs) in super::mailbox_rows_of(message_rows).inputs {
            if self.attachments.contains_key(&adoption) {
                continue;
            }
            if let Some(attachment) = inputs
                .iter()
                .rev()
                .find_map(|input| self.attachments.get(&input.event_id))
                .cloned()
            {
                self.attachments.insert(adoption, attachment);
            }
        }
    }

    /// Record `run_id` as a model segment of the task run its input row names
    /// (`task_run_id` of the payload), once, in row order.
    fn add_segment(&mut self, event: &MessageEvent, run_id: &str) {
        let Some(task_run) = segment_task_run(event, run_id) else {
            return;
        };
        if self.task_of_segment.contains_key(run_id) {
            return;
        }
        self.task_of_segment.insert(run_id.to_owned(), task_run.clone());
        self.task_segments.entry(task_run).or_default().push(run_id.to_owned());
    }

    fn round_mut(&mut self, payload: &serde_json::Value) -> Option<&mut StoredRound> {
        let run_id = text(payload, "run_id")?;
        let round = payload.get("round").and_then(serde_json::Value::as_u64)?;
        Some(self.rounds.entry(run_id).or_default().entry(round).or_default())
    }

    fn add_call(&mut self, payload: &serde_json::Value) {
        let (Some(call_id), Some(tool), Some(index)) = (
            text(payload, "call_id"),
            text(payload, "tool"),
            payload.get("index").and_then(serde_json::Value::as_u64),
        ) else {
            return;
        };
        let arguments = payload
            .get("arguments")
            .map_or_else(|| "{}".to_owned(), serde_json::Value::to_string);
        if let Some(round) = self.round_mut(payload) {
            round.calls.insert(
                index,
                StoredCall {
                    call_id,
                    tool,
                    arguments,
                },
            );
        }
    }

    fn add_result(&mut self, event: &MessageEvent, payload: &serde_json::Value) {
        let Some(call_id) = text(payload, "call_id") else {
            return;
        };
        let result = StoredResult {
            status: text(payload, "status").unwrap_or_else(|| "unknown".to_owned()),
            result_bytes: payload
                .get("result_bytes")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or_default(),
            document_id: payload
                .get("document")
                .and_then(|document| text(document, "document_id")),
            content: event.content.clone(),
        };
        if let Some(round) = self.round_mut(payload) {
            round.results.insert(call_id, result);
        }
    }

    /// The tool calls of `run_id` in round and call order, each with whether
    /// its result was stored; none when it made none.
    pub(crate) fn interrupted_calls(&self, run_id: &str) -> Vec<InterruptedCall> {
        self.rounds.get(run_id).map_or_else(Vec::new, |rounds| {
            rounds
                .values()
                .flat_map(|round| {
                    round.calls.values().map(|call| InterruptedCall {
                        name: call.tool.clone(),
                        arguments: call.arguments.clone(),
                        has_result: round.results.contains_key(&call.call_id),
                    })
                })
                .collect()
        })
    }

    /// The tool rounds of `run_id` in replay form, `None` when it made none.
    pub(crate) fn replay_of_run(&self, run_id: &str) -> Option<TurnReplay> {
        let mut replay = TurnReplay::default();
        for round in self.rounds.get(run_id)?.values() {
            replay.push_round(round);
        }
        (!replay.messages.is_empty()).then_some(replay)
    }

    /// The document ids the tool results of `run_id` point at (a result that
    /// was stored as a document), in call order and without repeats. For a
    /// child task run the results of its model segments count as its own, in
    /// input order, before those stored under the task run itself; that needs a
    /// log read with its message rows ([`Self::load`]).
    pub(crate) fn document_ids_of_run(&self, run_id: &str) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        let segments = self.task_segments.get(run_id).map_or(&[][..], Vec::as_slice);
        let runs = segments.iter().map(String::as_str).chain(std::iter::once(run_id));
        for rounds in runs.filter_map(|run| self.rounds.get(run)) {
            for round in rounds.values() {
                for call in round.calls.values() {
                    let document = round
                        .results
                        .get(&call.call_id)
                        .and_then(|result| result.document_id.as_ref());
                    if let Some(id) = document
                        && !ids.contains(id)
                    {
                        ids.push(id.clone());
                    }
                }
            }
        }
        ids
    }

    /// The run of each reply in `replies` (oldest first), matched with the
    /// stored assistant messages from the newest back by their text. A reply
    /// that does not match its stored message, and every older one, gets
    /// `None`: a run is never guessed.
    pub(crate) fn runs_of_replies(&self, replies: &[&str]) -> Vec<Option<&str>> {
        let mut runs = vec![None; replies.len()];
        let pairs = runs
            .iter_mut()
            .rev()
            .zip(replies.iter().rev().zip(self.assistant_runs.iter().rev()));
        for (slot, (reply, (stored, run))) in pairs {
            if *reply != stored.as_str() {
                break;
            }
            *slot = Some(run.as_str());
        }
        runs
    }

    /// The stored attachments of the log, by the event id of the user message
    /// each belongs to. Holds only what the load read: the rows of the session's
    /// own scoped read.
    pub(crate) fn into_attachments(self) -> HashMap<String, Attachment> {
        self.attachments
    }

    /// The stored attachment of the user message `user_event_id`, if any.
    pub(crate) fn attachment_of(&self, user_event_id: &str) -> Option<&Attachment> {
        self.attachments.get(user_event_id)
    }

    /// The run of the stored message `event_id`, if the log holds that message
    /// with a run id.
    pub(crate) fn run_of_event(&self, event_id: &str) -> Option<&str> {
        self.run_of_event.get(event_id).map(String::as_str)
    }

    /// Whether a read window of [`REPLAY_ROW_LIMIT`] rows came back full.
    pub(crate) const fn window_full(&self) -> bool {
        self.window_full
    }

    /// The stored turns as history messages, in order: each user message with
    /// its stored attachment's tail (the prefix is not replayed), each assistant
    /// reply preceded by the tool rounds of its run. Event ids line up with the
    /// messages, `None` for a replayed tool message.
    ///
    /// A child task's tool rows are written under its model segment runs, not
    /// under the task run its reply is stored with; the rounds of a task's
    /// segments are replayed as the task run's own, in input order: before a
    /// later segment's input (steering), before the task's reply, and, for a
    /// task that stored no reply (killed, failed), before the next user turn or
    /// at the end. A log without segment rows replays exactly the runs' own
    /// rounds.
    pub(crate) fn expand_turns(&self, turns: Vec<ConversationTurn>) -> History {
        let mut out = History::default();
        let mut replayed_runs: HashSet<&str> = HashSet::new();
        // The task run of the newest user turn, while its segments may still
        // hold rounds that were not replayed.
        let mut open_task: Option<&str> = None;
        for turn in turns {
            let event_id = turn.message_event_id.clone();
            let run = event_id
                .as_deref()
                .and_then(|id| self.run_of_event.get(id))
                .map(String::as_str);
            if turn.role == "user" {
                let task = run.and_then(|run_id| self.task_of_run(run_id));
                if let Some(previous) = open_task
                    && task != Some(previous)
                {
                    self.replay_segments(&mut out, &mut replayed_runs, previous, None);
                }
                // A later segment's input follows the rounds of the segments
                // before it; the task's own input precedes all of them.
                if let (Some(task_run), Some(run_id)) = (task, run)
                    && task_run != run_id
                {
                    self.replay_segments(&mut out, &mut replayed_runs, task_run, Some(run_id));
                }
                open_task = task;
            } else if turn.role == "assistant"
                && let Some(run_id) = run
            {
                self.replay_segments(&mut out, &mut replayed_runs, run_id, None);
                if open_task == Some(run_id) {
                    open_task = None;
                }
            }
            // The rows are read newest first up to a cap, so the oldest turn
            // can be an assistant reply whose user message was cut: its tool
            // rounds would open the history without a question. The run is
            // marked replayed either way, so a later reply of the same run
            // does not replay the rounds out of their place.
            if turn.role == "assistant"
                && let Some(run_id) = run
                && replayed_runs.insert(run_id)
                && !out.messages.is_empty()
                && let Some(replay) = self.replay_of_run(run_id)
            {
                out.push_replay(&replay);
            }
            let content = match (
                turn.role.as_str(),
                event_id.as_deref().and_then(|id| self.attachments.get(id)),
            ) {
                ("user", Some(attachment)) => {
                    out.attachments += 1;
                    attachment.replayed(&turn.content)
                }
                _ => turn.content,
            };
            out.messages
                .push(crate::agent::turn_contracts::stored_turn_message(turn.role, content));
            out.event_ids.push(event_id);
        }
        if let Some(task_run) = open_task {
            self.replay_segments(&mut out, &mut replayed_runs, task_run, None);
        }
        out
    }

    /// The task run `run_id` belongs to when it is a model segment of one, or
    /// `run_id` itself when it is a task run with segments; `None` otherwise.
    fn task_of_run<'a>(&'a self, run_id: &'a str) -> Option<&'a str> {
        self.task_of_segment
            .get(run_id)
            .map(String::as_str)
            .or_else(|| self.task_segments.contains_key(run_id).then_some(run_id))
    }

    /// Replay the tool rounds of the model segments of `task_run` not yet
    /// replayed, in input order, up to (without) `until`. Marked replayed
    /// either way, as in [`Self::expand_turns`]. Each round goes through
    /// [`TurnReplay::push_round`], so a call without a stored result (an
    /// interrupted round) is closed by a stub result.
    fn replay_segments<'a>(
        &'a self,
        out: &mut History,
        replayed_runs: &mut HashSet<&'a str>,
        task_run: &str,
        until: Option<&str>,
    ) {
        let Some(segment_runs) = self.task_segments.get(task_run) else {
            return;
        };
        for segment_run in segment_runs {
            if until == Some(segment_run.as_str()) {
                break;
            }
            if replayed_runs.insert(segment_run.as_str())
                && !out.messages.is_empty()
                && let Some(replay) = self.replay_of_run(segment_run)
            {
                out.push_replay(&replay);
            }
        }
    }
}

/// A replayed result message, kept so it can be turned into a stub.
#[derive(Debug, Clone)]
pub struct ReplayedResult {
    /// Index of the result message in the messages that hold it.
    index: usize,
    wire_id: String,
    tool: String,
    status: String,
    bytes: u64,
    document_id: Option<String>,
}

/// The tool rounds of one run as history messages: for each round an
/// assistant envelope carrying the calls, then one `tool` message per call.
#[derive(Debug, Clone, Default)]
pub struct TurnReplay {
    pub(crate) messages: Vec<ChatMessage>,
    results: Vec<ReplayedResult>,
}

impl PartialEq for TurnReplay {
    fn eq(&self, other: &Self) -> bool {
        crate::agent::turn_history::same_messages(&self.messages, &other.messages)
    }
}

impl Eq for TurnReplay {}

/// The turns of a session as history messages, with their tool rounds.
#[derive(Debug, Default)]
pub(crate) struct History {
    pub messages: Vec<ChatMessage>,
    /// The stored event of each message, index for index.
    pub event_ids: Vec<Option<String>>,
    /// User messages that were replayed with their stored attachment's tail.
    pub(crate) attachments: usize,
    results: Vec<ReplayedResult>,
}

const MISSING_RESULT: &str = "[no result was stored for this call]";

fn result_message(wire_id: &str, content: &str) -> ChatMessage {
    ChatMessage::tool(serde_json::json!({ "tool_call_id": wire_id, "content": content }).to_string())
}

impl TurnReplay {
    fn push_round(&mut self, round: &StoredRound) {
        if round.calls.is_empty() {
            return;
        }
        let calls: Vec<ToolCall> = round
            .calls
            .values()
            .map(|call| ToolCall {
                id: wire_id(&call.call_id),
                name: call.tool.clone(),
                arguments: call.arguments.clone(),
            })
            .collect();
        self.messages
            .push(ChatMessage::assistant(build_native_assistant_history("", &calls, None)));
        for call in round.calls.values() {
            let id = wire_id(&call.call_id);
            let stored = round.results.get(&call.call_id);
            let content = stored.map_or(MISSING_RESULT, |result| result.content.as_str());
            self.results.push(ReplayedResult {
                index: self.messages.len(),
                wire_id: id.clone(),
                tool: call.tool.clone(),
                status: stored.map_or_else(|| "missing".to_owned(), |result| result.status.clone()),
                bytes: stored.map_or(0, |result| result.result_bytes),
                document_id: stored.and_then(|result| result.document_id.clone()),
            });
            self.messages.push(result_message(&id, content));
        }
    }
}

impl History {
    /// Append `replay` after the messages held so far.
    fn push_replay(&mut self, replay: &TurnReplay) {
        let base = self.messages.len();
        self.messages.extend(replay.messages.iter().cloned());
        self.event_ids.extend(replay.messages.iter().map(|_| None));
        self.results.extend(replay.results.iter().map(|result| ReplayedResult {
            index: result.index + base,
            ..result.clone()
        }));
    }

    /// Replace the oldest replayed results by a stub, as many as it takes for
    /// the request (`leading`, these turns, `request`) to fit under the
    /// compaction warning threshold. Nothing else is dropped or changed.
    /// Returns how many results were stubbed.
    pub(crate) fn fit(
        &mut self,
        leading: &ChatMessage,
        request: &ChatMessage,
        config: &crate::config::AgentCompactionConfig,
    ) -> usize {
        fit_results(
            &mut self.messages,
            &self.results,
            std::slice::from_ref(leading),
            std::slice::from_ref(request),
            config,
        )
    }

    /// Replace every replayed tool result by its stub, whatever the budget.
    /// Returns how many results were stubbed.
    pub(crate) fn stub_all_results(&mut self) -> usize {
        let mut stubbed = 0;
        for result in &self.results {
            let Some(message) = self.messages.get_mut(result.index) else {
                continue;
            };
            *message = result_message(&result.wire_id, &stub_text(result));
            stubbed += 1;
        }
        stubbed
    }
}

/// Replace the oldest of `results` (in `messages`) by a stub until
/// `before`, `messages` and `after` together fit under the compaction warning
/// threshold. Returns how many were stubbed.
fn fit_results(
    messages: &mut [ChatMessage],
    results: &[ReplayedResult],
    before: &[ChatMessage],
    after: &[ChatMessage],
    config: &crate::config::AgentCompactionConfig,
) -> usize {
    if results.is_empty() {
        return 0;
    }
    let mut whole = Vec::with_capacity(messages.len() + before.len() + after.len());
    whole.extend(before.iter().cloned());
    whole.extend(messages.iter().cloned());
    whole.extend(after.iter().cloned());
    let budget = plan_context_budget(&whole, config, PRE_TURN_FLUSH_THRESHOLD);
    if !budget.over_warning {
        return 0;
    }
    // `excess` is in planned units (the calibration in force applies); each
    // saving is measured the same way, so both sides of the comparison agree.
    let mut excess = budget.used_tokens.saturating_sub(budget.warning_threshold_tokens);
    let mut stubbed = 0;
    for result in results {
        if excess == 0 {
            break;
        }
        let Some(message) = messages.get_mut(result.index) else {
            continue;
        };
        let stub = result_message(&result.wire_id, &stub_text(result));
        let saved = planned_message_tokens(message, config).saturating_sub(planned_message_tokens(&stub, config));
        if saved == 0 {
            continue;
        }
        *message = stub;
        excess = excess.saturating_sub(saved);
        stubbed += 1;
    }
    stubbed
}

/// One message's tokens in the units [`plan_context_budget`] compares with its
/// limit, so a saving is subtracted from the same measure as the excess.
fn planned_message_tokens(message: &ChatMessage, config: &crate::config::AgentCompactionConfig) -> usize {
    plan_context_budget(std::slice::from_ref(message), config, PRE_TURN_FLUSH_THRESHOLD).used_tokens
}

/// Terminal chat: replace the oldest replayed results held in `view` by a
/// stub until `view` and the `request` that follows it fit under the warning
/// threshold. `replays` are the replayed rounds of the view's turns, oldest
/// first; a result is found in the view by its bytes, in order, and one that
/// is not found is left alone. Returns how many were stubbed.
pub(crate) fn stub_replayed_results(
    view: &mut [ChatMessage],
    replays: &[&TurnReplay],
    request: &ChatMessage,
    config: &crate::config::AgentCompactionConfig,
) -> usize {
    let mut found = Vec::new();
    let mut cursor = 0;
    for replay in replays {
        for result in &replay.results {
            let Some(original) = replay.messages.get(result.index) else {
                continue;
            };
            let Some(offset) = view.get(cursor..).and_then(|rest| {
                rest.iter()
                    .position(|m| m.role == "tool" && m.content == original.content)
            }) else {
                continue;
            };
            let index = cursor.saturating_add(offset);
            found.push(ReplayedResult {
                index,
                ..result.clone()
            });
            cursor = index.saturating_add(1);
        }
    }
    fit_results(view, &found, &[], std::slice::from_ref(request), config)
}

/// The one-line text a cleared result is replaced by; one wording on every
/// surface (see `context::reduce::clear`).
fn stub_text(result: &ReplayedResult) -> String {
    crate::context::reduce::clear::cleared_result_text(
        &result.tool,
        &result.status,
        result.bytes,
        result.document_id.as_deref(),
    )
}
