//! The stored record of one session as a single JSON document: its runs, and
//! in each run the user messages, the model's responses with their tool calls
//! and usage, and the tool results with their full stored output.
//!
//! Everything is read back from the session's own rows of the durable log
//! (`message_events`), through the same session read the replay uses, so rows
//! of an erased scope or of a deleted rf message are not in it. Nothing is
//! re-derived from a raw payload: every text is the redacted form the writer
//! stored. A field the store does not hold is left out.
//!
//! A tool result above its inline share was stored as a document; its output
//! is that document's chunks read back in order. A model segment of a child
//! task run is exported as part of the task run, as the replay merges it.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::replay::{payload_of, segment_task_run, text};
use super::tool_rows::{TOOL_CALL_EVENT_TYPE, TOOL_RESULT_EVENT_TYPE};
use crate::memory::{Memory, MemoryPrincipal, MessageEvent, SessionContextQuery};

/// Version of the exported document's shape.
const EXPORT_SCHEMA_VERSION: u64 = 1;
/// Rows read per page (the store's own page cap).
const PAGE_ROWS: usize = 500;
/// Upper bound on the rows of one export; a larger session is refused rather
/// than exported in part.
const MAX_ROWS: usize = 200_000;
/// Upper bound on the chunks read back for one stored tool output.
const MAX_DOCUMENT_CHUNKS: usize = 4_096;
/// Characters of a chunk the document chunker cut out of one longer block at a
/// fixed width (no whitespace to cut at): the next chunk continues it directly.
const HARD_SPLIT_CHARS: usize = crate::memory::chunker::DOCUMENT_CHUNK_TOKENS * 4;

const MESSAGE_EVENT_TYPE: &str = "message.created";
const USAGE_EVENT_TYPE: &str = crate::context::budget::record::REPORTED_EVENT_TYPE;
const FINALIZED_EVENT_TYPE: &str = "turn.finalized";
const SETTLED_EVENT_TYPE: &str = "usage.settled";

/// One run of the session as it is assembled.
struct RunRecord {
    run_id: String,
    started_at: String,
    finished_at: Option<String>,
    status: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    cost_usd: Option<f64>,
    steps: Vec<Map<String, Value>>,
    /// The assistant step of each provider round, by round number.
    rounds: HashMap<u64, usize>,
}

impl RunRecord {
    fn new(run_id: String, started_at: String) -> Self {
        Self {
            run_id,
            started_at,
            finished_at: None,
            status: None,
            provider: None,
            model: None,
            cost_usd: None,
            steps: Vec::new(),
            rounds: HashMap::new(),
        }
    }

    fn push(&mut self, timestamp: &str, role: &str) -> usize {
        let mut step = Map::new();
        step.insert("index".to_owned(), json!(self.steps.len()));
        step.insert("timestamp".to_owned(), json!(timestamp));
        step.insert("role".to_owned(), json!(role));
        let index = self.steps.len();
        self.steps.push(step);
        index
    }

    /// The assistant step of provider round `round`, opened at `timestamp`
    /// when the round has none yet.
    fn round_step(&mut self, round: u64, timestamp: &str) -> usize {
        if let Some(index) = self.rounds.get(&round) {
            return *index;
        }
        let index = self.push(timestamp, "assistant");
        self.rounds.insert(round, index);
        index
    }

    /// Attach a stored reply: to the newest response step that carries no
    /// tool call and no text (the final round's usage step), or as a new step.
    fn reply(&mut self, timestamp: &str, reply: &str) {
        let open = self.steps.iter().rposition(|step| {
            step.get("role").and_then(Value::as_str) == Some("assistant")
                && !step.contains_key("tool_calls")
                && !step.contains_key("text")
        });
        let index = open.unwrap_or_else(|| self.push(timestamp, "assistant"));
        if let Some(step) = self.steps.get_mut(index) {
            step.insert("text".to_owned(), json!(reply));
        }
    }

    fn step_mut(&mut self, index: usize) -> Option<&mut Map<String, Value>> {
        self.steps.get_mut(index)
    }
}

/// The export of the session `principal` names: every run, or only the newest
/// one when `last_run_only`. An empty session is an error.
pub(super) async fn export_session(
    memory: &dyn Memory,
    principal: &MemoryPrincipal,
    last_run_only: bool,
) -> anyhow::Result<Value> {
    let session_key = principal
        .session_key
        .clone()
        .ok_or_else(|| anyhow::anyhow!("the transcript export needs a session key"))?;
    let rows = session_rows(memory, principal).await?;
    anyhow::ensure!(!rows.is_empty(), "session {session_key} has no stored rows");
    let mut runs = assemble_runs(memory, principal, &rows).await;
    if last_run_only && runs.len() > 1 {
        runs.drain(..runs.len().saturating_sub(1));
    }
    anyhow::ensure!(!runs.is_empty(), "session {session_key} has no stored run");
    let totals = totals_of(&runs);
    Ok(json!({
        "schema_version": EXPORT_SCHEMA_VERSION,
        "session_key": session_key,
        "runs": runs.into_iter().map(run_json).collect::<Vec<_>>(),
        "totals": totals,
    }))
}

/// Every row of the session, oldest first, read in pages through the session
/// read the replay uses.
async fn session_rows(memory: &dyn Memory, principal: &MemoryPrincipal) -> anyhow::Result<Vec<MessageEvent>> {
    let mut rows: Vec<MessageEvent> = Vec::new();
    let mut before = i64::MAX;
    loop {
        let query = SessionContextQuery {
            principal: principal.clone(),
            since_event_id: None,
            limit: PAGE_ROWS,
            include_roles: Vec::new(),
        };
        let page = memory.load_session_context_before(query, before).await?;
        let page_len = page.len();
        let Some(oldest) = page.iter().map(|event| event.id).min() else {
            break;
        };
        anyhow::ensure!(oldest < before, "the session read did not advance");
        rows.extend(page);
        anyhow::ensure!(
            rows.len() <= MAX_ROWS,
            "the session holds more than {MAX_ROWS} rows; it is not exported in part"
        );
        if page_len < PAGE_ROWS {
            break;
        }
        before = oldest;
    }
    rows.sort_by_key(|event| event.id);
    Ok(rows)
}

/// Group the rows into runs, in order of each run's first row.
///
/// A delivered mailbox message is shown once, as its adoption row, in the
/// first run it woke (the adoption row's own run id is the sender's); the
/// continuation inputs of the woken runs are not shown. An adoption row that
/// woke no run keeps its own entry.
async fn assemble_runs(memory: &dyn Memory, principal: &MemoryPrincipal, rows: &[MessageEvent]) -> Vec<RunRecord> {
    let mailbox = super::mailbox_rows_of(rows);
    // A model segment's input row names its task run; its rows belong there.
    let mut task_of_segment: HashMap<String, String> = HashMap::new();
    for event in rows {
        if event.event_type == MESSAGE_EVENT_TYPE
            && event.role == "user"
            && let Some(run_id) = event.run_id.as_deref()
            && let Some(task_run) = segment_task_run(event, run_id)
        {
            task_of_segment.entry(run_id.to_owned()).or_insert(task_run);
        }
    }
    let mut runs: Vec<RunRecord> = Vec::new();
    let mut run_index: HashMap<String, usize> = HashMap::new();
    for event in rows {
        let Some(row_run) = mailbox.first_woken_run(&event.event_id).or(event.run_id.as_deref()) else {
            continue;
        };
        let run_id = task_of_segment.get(row_run).map_or(row_run, String::as_str);
        let index = *run_index.entry(run_id.to_owned()).or_insert_with(|| {
            runs.push(RunRecord::new(run_id.to_owned(), event.created_at.clone()));
            runs.len().saturating_sub(1)
        });
        if mailbox.continuations.contains(&event.id) {
            continue;
        }
        if let Some(run) = runs.get_mut(index) {
            add_row(memory, principal, run, event).await;
        }
    }
    runs
}

async fn add_row(memory: &dyn Memory, principal: &MemoryPrincipal, run: &mut RunRecord, event: &MessageEvent) {
    let at = event.created_at.as_str();
    match event.event_type.as_str() {
        MESSAGE_EVENT_TYPE if event.role == "user" => {
            let index = run.push(at, "user");
            if let Some(step) = run.step_mut(index) {
                step.insert("text".to_owned(), json!(event.content));
            }
        }
        MESSAGE_EVENT_TYPE if event.role == "assistant" => run.reply(at, &event.content),
        USAGE_EVENT_TYPE => {
            if let Some(payload) = payload_of(event)
                && let Some(round) = payload.get("iteration").and_then(Value::as_u64)
            {
                run.provider = run.provider.take().or_else(|| text(&payload, "provider"));
                run.model = run.model.take().or_else(|| text(&payload, "model"));
                let usage = usage_of(&payload);
                let index = run.round_step(round, at);
                if let Some(step) = run.step_mut(index)
                    && !usage.is_empty()
                {
                    step.insert("usage".to_owned(), Value::Object(usage));
                }
            }
        }
        TOOL_CALL_EVENT_TYPE => {
            if let Some(payload) = payload_of(event)
                && let Some(round) = payload.get("round").and_then(Value::as_u64)
            {
                let call = json!({
                    "call_id": text(&payload, "call_id"),
                    "tool": text(&payload, "tool"),
                    "arguments": payload.get("arguments").cloned().unwrap_or_else(|| json!({})),
                });
                let index = run.round_step(round, at);
                if let Some(step) = run.step_mut(index)
                    && let Value::Array(calls) = step.entry("tool_calls").or_insert_with(|| json!([]))
                {
                    calls.push(call);
                }
            }
        }
        TOOL_RESULT_EVENT_TYPE => {
            if let Some(payload) = payload_of(event) {
                let result = tool_result(memory, principal, event, &payload).await;
                let index = run.push(at, "tool");
                if let Some(step) = run.step_mut(index) {
                    step.extend(result);
                }
            }
        }
        FINALIZED_EVENT_TYPE => {
            run.finished_at = Some(event.created_at.clone());
            run.status = payload_of(event).and_then(|payload| text(&payload, "status"));
        }
        SETTLED_EVENT_TYPE => {
            if let Some(payload) = payload_of(event) {
                if let Some(cost) = payload.get("cost_usd").and_then(Value::as_f64) {
                    run.cost_usd = Some(run.cost_usd.unwrap_or_default() + cost);
                }
                if let Some(provider) = text(&payload, "provider") {
                    run.provider = Some(provider);
                }
                if let Some(model) = text(&payload, "model") {
                    run.model = Some(model);
                }
            }
        }
        _ => {}
    }
}

/// The usage a per-request row recorded, under the export's names.
fn usage_of(payload: &Value) -> Map<String, Value> {
    let mut usage = Map::new();
    for (from, to) in [
        ("reported_input_tokens", "input_tokens"),
        ("completion_tokens", "output_tokens"),
        ("cache_read_input_tokens", "cached_tokens"),
        ("cache_creation_input_tokens", "cache_write_tokens"),
    ] {
        if let Some(count) = payload.get(from).and_then(Value::as_u64) {
            usage.insert(to.to_owned(), json!(count));
        }
    }
    if !usage.is_empty()
        && let Some(source) = text(payload, "usage_source")
    {
        usage.insert("source".to_owned(), json!(source));
    }
    usage
}

/// The fields of a tool step: what the result row stored, with the full
/// output read back from its document when the row holds only a preview.
async fn tool_result(
    memory: &dyn Memory,
    principal: &MemoryPrincipal,
    event: &MessageEvent,
    payload: &Value,
) -> Map<String, Value> {
    let result_bytes = payload.get("result_bytes").and_then(Value::as_u64).unwrap_or_default();
    let inline_bytes = payload.get("inline_bytes").and_then(Value::as_u64).unwrap_or_default();
    let document_id = payload
        .get("document")
        .and_then(|document| text(document, "document_id"));
    let document = match document_id.as_deref() {
        Some(id) => document_text(memory, principal, id).await,
        None => None,
    };
    let mut step = Map::new();
    step.insert("call_id".to_owned(), json!(text(payload, "call_id")));
    step.insert("tool".to_owned(), json!(text(payload, "tool")));
    step.insert("status".to_owned(), json!(text(payload, "status")));
    if let Some(executed) = payload.get("executed").and_then(Value::as_bool) {
        step.insert("executed".to_owned(), json!(executed));
    }
    step.insert("output_bytes".to_owned(), json!(result_bytes));
    let truncated = match document {
        Some((output, complete)) => {
            step.insert("output".to_owned(), json!(output));
            step.insert("output_source".to_owned(), json!("document_chunks"));
            !complete
        }
        None => {
            step.insert("output".to_owned(), json!(event.content));
            step.insert("output_source".to_owned(), json!("inline"));
            inline_bytes < result_bytes
        }
    };
    if truncated {
        step.insert("output_truncated".to_owned(), json!(true));
    }
    step
}

/// The stored text of document `document_id`: its chunks in order, joined the
/// way the chunker cut them (directly after a fixed-width cut, by a blank line
/// otherwise), and whether every chunk was read. `None` when the document has
/// no readable chunk.
async fn document_text(memory: &dyn Memory, principal: &MemoryPrincipal, document_id: &str) -> Option<(String, bool)> {
    let mut joined = String::new();
    let mut previous_chars: Option<usize> = None;
    for index in 0..MAX_DOCUMENT_CHUNKS {
        let chunk_id = format!("{document_id}:chunk:{index}");
        let chunk = match memory.get_document_chunk_scoped(&chunk_id, principal).await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return previous_chars.map(|_| (joined, true)),
            Err(error) => {
                tracing::warn!(
                    error = %crate::agent::diagnostics::error_class(&error),
                    "a stored tool output chunk is unreadable; the export keeps the row's own text"
                );
                return None;
            }
        };
        if previous_chars.is_some_and(|chars| chars != HARD_SPLIT_CHARS) {
            joined.push_str("\n\n");
        }
        previous_chars = Some(chunk.content.chars().count());
        joined.push_str(&chunk.content);
    }
    Some((joined, false))
}

/// Sums over the exported runs; a total the store holds nothing for is left out.
fn totals_of(runs: &[RunRecord]) -> Value {
    let mut totals = Map::new();
    let steps: usize = runs.iter().map(|run| run.steps.len()).sum();
    totals.insert("steps".to_owned(), json!(steps));
    let usages: Vec<&Map<String, Value>> = runs
        .iter()
        .flat_map(|run| run.steps.iter())
        .filter_map(|step| step.get("usage").and_then(Value::as_object))
        .collect();
    totals.insert("requests".to_owned(), json!(usages.len()));
    for key in ["input_tokens", "output_tokens", "cached_tokens", "cache_write_tokens"] {
        let counts: Vec<u64> = usages
            .iter()
            .filter_map(|usage| usage.get(key).and_then(Value::as_u64))
            .collect();
        if !counts.is_empty() {
            totals.insert(
                key.to_owned(),
                json!(counts.iter().fold(0u64, |sum, n| sum.saturating_add(*n))),
            );
        }
    }
    let mut sources: Vec<&str> = usages
        .iter()
        .filter_map(|usage| usage.get("source").and_then(Value::as_str))
        .collect();
    sources.sort_unstable();
    sources.dedup();
    if !sources.is_empty() {
        totals.insert("usage_sources".to_owned(), json!(sources));
    }
    let costs: Vec<f64> = runs.iter().filter_map(|run| run.cost_usd).collect();
    if !costs.is_empty() {
        totals.insert("cost_usd".to_owned(), json!(costs.iter().sum::<f64>()));
    }
    Value::Object(totals)
}

fn run_json(run: RunRecord) -> Value {
    let mut out = Map::new();
    out.insert("run_id".to_owned(), json!(run.run_id));
    out.insert("started_at".to_owned(), json!(run.started_at));
    if let Some(finished_at) = run.finished_at.as_ref() {
        out.insert("finished_at".to_owned(), json!(finished_at));
    }
    let status = match (run.finished_at.as_ref(), run.status) {
        (None, _) => "interrupted".to_owned(),
        (Some(_), Some(status)) => status,
        (Some(_), None) => "finalized".to_owned(),
    };
    out.insert("status".to_owned(), json!(status));
    if let Some(provider) = run.provider {
        out.insert("provider".to_owned(), json!(provider));
    }
    if let Some(model) = run.model {
        out.insert("model".to_owned(), json!(model));
    }
    if let Some(cost) = run.cost_usd {
        out.insert("cost_usd".to_owned(), json!(cost));
    }
    out.insert(
        "steps".to_owned(),
        Value::Array(run.steps.into_iter().map(Value::Object).collect()),
    );
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::budget::anchor::{Calibration, LocalPlan, RequestBudget, UsageAnchors};
    use crate::context::budget::record::settle_round;
    use crate::llm::route_decision::TokenUsage;
    use crate::memory::{MemoryFabric, MessageEventScope, SqliteMemory};
    use crate::providers::traits::{ChatResponse, ChatTrace};
    use std::sync::Arc;

    #[tokio::test]
    async fn transcript_export_persists_served_route_provider_and_model_over_hint_selector() {
        let dir = tempfile::tempdir().expect("tempdir");
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(dir.path()).expect("sqlite memory"));
        let fabric = MemoryFabric::new(Arc::clone(&memory), "ws-route");
        let scope = MessageEventScope::new(
            crate::memory::MessageEventSource::Chat,
            crate::memory::MemoryVisibility::Session,
        )
        .with_run_id("run-route-1")
        .with_owner_id("local-user")
        .with_session_key("chat-route-test");

        fabric
            .record_inbound_user_message(scope.clone(), "Reply R6-QWEN-OK", None, None)
            .await
            .expect("record user message");

        let anchors = UsageAnchors::default();
        let planned = RequestBudget {
            request_ordinal: 1,
            calibration: Calibration::NONE,
            plan: LocalPlan {
                history_tokens: 120,
                tool_tokens: 0,
                heuristic: false,
            },
            ratio_milli: None,
        };
        let trace = ChatTrace {
            response: ChatResponse {
                text: Some("R6-QWEN-OK".to_string()),
                tool_calls: Vec::new(),
                reasoning_content: None,
            },
            attempts: Vec::new(),
            final_provider: "custom:https://user:secret@maas.example.invalid/compatible-mode/v1".to_string(),
            final_model: "qwen4-35b-a3b".to_string(),
            served_member: None,
            tokens_used: TokenUsage::reported(Some(1_200), Some(24), Some(1_224)),
        };
        settle_round(
            &anchors,
            &planned,
            &trace,
            (0, "openai-codex", "hint:qwen4-fast"),
            Some((&fabric, scope.clone())),
        )
        .await;

        fabric
            .record_assistant_message(scope.clone(), "R6-QWEN-OK")
            .await
            .expect("record assistant message");
        fabric
            .record_runtime_event(
                scope.clone(),
                FINALIZED_EVENT_TYPE,
                "status=completed",
                Some(json!({"status": "completed"}).to_string()),
            )
            .await
            .expect("record finalized");

        let mut principal = MemoryPrincipal::default();
        principal.workspace_id = "ws-route".to_string();
        principal.owner_id = Some("local-user".to_string());
        principal.session_key = Some("chat-route-test".to_string());

        let exported = export_session(memory.as_ref(), &principal, false)
            .await
            .expect("export_session");
        let runs = exported.get("runs").and_then(Value::as_array).expect("runs array");
        assert_eq!(runs.len(), 1);
        let first_run = runs.first().expect("first run");
        assert_eq!(
            first_run.get("provider").and_then(Value::as_str),
            Some("custom:https://[redacted]@maas.example.invalid/compatible-mode/v1"),
            "persisted run provider must match redacted served route provider, not unrouted default provider"
        );
        assert_eq!(
            first_run.get("model").and_then(Value::as_str),
            Some("qwen4-35b-a3b"),
            "persisted run model must match served target model, not hint:qwen4-fast"
        );
    }
}
