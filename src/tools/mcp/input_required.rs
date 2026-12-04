//! MCP multi round-trip requests (protocol 2026-07-28): a server may answer
//! `tools/call` or `resources/read` with `input_required` instead of a result,
//! and a task (`tasks.rs`) may ask for input while it runs.
//!
//! PRX hands the server's questions to the model as a tool result that names
//! a handle. The model answers with `mcp_call action=respond`, and PRX retries
//! the original request (same server, same tool and arguments, or same URI)
//! with the model's `inputResponses` and the server's `requestState` exactly
//! as received; a task's input is sent with `tasks/update` instead. No PRX
//! prompt or confirmation is added.
//!
//! - A pending request lives in a process-wide map until it is answered or the
//!   process ends. There is no expiry and no cap. Handles are random UUIDs and
//!   are not bound to the calling session: whoever holds the handle may answer.
//! - A handle stands for one pending call or read. It is consumed when the
//!   server answers the retry with a result or a JSON-RPC error. When the
//!   server answers the retry with `input_required` again (for example an
//!   approval that is not done yet), the same handle stays valid and now holds
//!   the server's newest `requestState` and requests, so every later retry
//!   (also one after an out-of-band step such as an approval page) sends the
//!   latest state. When the retry gets no answer (connect failure, transport
//!   failure, timeout) or the model's reply is malformed, the handle stays
//!   valid unchanged. A new call of the tool is a new request without state;
//!   the result text tells the model to answer the handle instead.
//! - Sampling and roots requests (deprecated) are answered by PRX with an error
//!   for their key; the model answers only elicitation requests.
//! - `requestState` may encode server secrets. It is held in a type without
//!   `Debug` or `Display`, and is never rendered or returned. Debug logs name
//!   it only by the first 12 hex of its SHA-256.

use super::McpTool;
use super::resources::{self, AttachedPeer};
use super::result::render_call_response;
use super::tasks;
use super::within;
use crate::tools::traits::ToolResult;
use anyhow::{anyhow, bail};
use parking_lot::Mutex;
use rmcp::model::{
    CallToolRequestParams, ElicitRequestParams, ElicitResult, InputRequest, InputRequests, InputRequiredResult,
    InputResponses, JsonObject, ReadResourceRequestParams, ReadResourceResponse, UpdateTaskParams,
};
use rmcp::service::ServiceError;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;
use uuid::Uuid;

/// The error for a handle that is unknown or was already answered.
const UNKNOWN_HANDLE: &str = "unknown or already answered input handle";

/// JSON-RPC "method not found", the answer PRX gives for an input request it
/// does not serve (sampling, roots, or a kind it does not know).
const METHOD_NOT_FOUND: i64 = -32601;

/// The request a pending handle retries.
pub(super) enum PendingKind {
    /// A `tools/call` of `tool` with exactly these arguments.
    Call {
        tool: String,
        arguments: Option<JsonObject>,
    },
    /// A `resources/read` of `uri`.
    Read { uri: String },
    /// Input a running task asks for, answered with `tasks/update`. An
    /// inline task is waited for again after the update; a `background`
    /// one is left running.
    Task { task_id: String, background: bool },
}

/// The server's opaque `requestState`. Deliberately without `Debug`,
/// `Display` or `Clone`: it is only ever moved into the retry's parameters.
struct RequestState(String);

/// One request waiting for the model's answer.
struct Pending {
    kind: PendingKind,
    server: String,
    request_state: Option<RequestState>,
    input_requests: InputRequests,
}

/// Every pending request of the process, by handle.
static PENDING: LazyLock<Mutex<HashMap<Uuid, Pending>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// An `input_required` answer to a `tools/call`, carried out of the call
/// paths as an error so the dispatcher, which knows the tool and its
/// arguments, can issue the handle ([`settle_call`]).
///
/// Its `Display` and `Debug` never show the wrapped result, which holds the
/// server's `requestState`.
pub(super) struct InputRequiredSignal(InputRequiredResult);

impl InputRequiredSignal {
    pub(super) const fn new(result: InputRequiredResult) -> Self {
        Self(result)
    }
}

impl std::fmt::Display for InputRequiredSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MCP server asked for client input")
    }
}

impl std::fmt::Debug for InputRequiredSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InputRequiredSignal")
    }
}

impl std::error::Error for InputRequiredSignal {}

/// Turn an [`InputRequiredSignal`] from a call path into a handle for the
/// model; any other result passes through unchanged. `server`, `tool` and
/// `arguments` are exactly what the call sent.
pub(super) fn settle_call(
    result: anyhow::Result<(bool, String)>,
    server: &str,
    tool: String,
    arguments: Option<JsonObject>,
) -> anyhow::Result<(bool, String)> {
    settle_call_under(result, server, tool, arguments, None)
}

/// [`settle_call`], keeping a new `input_required` under `handle` when one is
/// given (the retry of that handle), else under a new handle.
fn settle_call_under(
    result: anyhow::Result<(bool, String)>,
    server: &str,
    tool: String,
    arguments: Option<JsonObject>,
    handle: Option<Uuid>,
) -> anyhow::Result<(bool, String)> {
    match result {
        Err(error) => match error.downcast::<InputRequiredSignal>() {
            Ok(signal) => {
                issue_under(PendingKind::Call { tool, arguments }, server, signal.0, handle).map(|text| (true, text))
            }
            Err(error) => Err(error),
        },
        done @ Ok(_) => done,
    }
}

/// Keep `result` under a new handle and render what the server asks.
pub(super) fn issue(kind: PendingKind, server: &str, result: InputRequiredResult) -> anyhow::Result<String> {
    issue_under(kind, server, result, None)
}

/// Keep `result` under `handle` (a retry answered with `input_required`
/// again: the handle now holds the newest state) or under a new handle.
fn issue_under(
    kind: PendingKind,
    server: &str,
    result: InputRequiredResult,
    handle: Option<Uuid>,
) -> anyhow::Result<String> {
    let input_requests = result.input_requests.unwrap_or_default();
    issue_with(
        kind,
        server,
        input_requests,
        result.request_state.map(RequestState),
        handle,
    )
}

/// Keep the input requests of a running task under a new handle; a task has
/// no `requestState`.
pub(super) fn issue_requests(kind: PendingKind, server: &str, input_requests: InputRequests) -> anyhow::Result<String> {
    issue_with(kind, server, input_requests, None, None)
}

fn issue_with(
    kind: PendingKind,
    server: &str,
    input_requests: InputRequests,
    request_state: Option<RequestState>,
    reuse: Option<Uuid>,
) -> anyhow::Result<String> {
    if input_requests.is_empty() && request_state.is_none() {
        bail!("MCP server '{server}' asked for client input without any request or request state");
    }
    let again = reuse.is_some();
    let handle = reuse.unwrap_or_else(Uuid::new_v4);
    let text = render(handle, server, &input_requests, again);
    tracing::debug!(
        server = server,
        requests = input_requests.len(),
        request_state = %state_digest(request_state.as_ref()),
        again = again,
        "MCP server asked for client input; handle issued"
    );
    PENDING.lock().insert(
        handle,
        Pending {
            kind,
            server: server.to_owned(),
            request_state,
            input_requests,
        },
    );
    Ok(text)
}

/// The first 12 hex of the SHA-256 of a `requestState`, or `-` without one;
/// matches the digests the server side logs.
fn state_digest(state: Option<&RequestState>) -> String {
    state.map_or_else(|| "-".to_owned(), |state| super::usage::opaque_hash(&state.0))
}

/// How a retry ended.
enum Outcome {
    /// The server answered: the handle is consumed.
    Answered(anyhow::Result<(bool, String)>),
    /// The server did not answer: the handle stays valid.
    Unanswered(anyhow::Error),
}

impl McpTool {
    /// Serve `respond` for the root `mcp_call` tool.
    pub(super) async fn execute_respond_action(&self, args: &Value) -> anyhow::Result<ToolResult> {
        Ok(match self.respond(args).await {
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

    async fn respond(&self, args: &Value) -> anyhow::Result<(bool, String)> {
        let handle = args
            .get("handle")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Missing 'handle' parameter"))?;
        let responses = args
            .get("responses")
            .and_then(Value::as_object)
            .ok_or_else(|| anyhow!("Missing 'responses' parameter"))?;
        let handle = Uuid::parse_str(handle.trim()).map_err(|_| anyhow!(UNKNOWN_HANDLE))?;
        // Taking the entry out is what makes a second answer of the same
        // handle fail, also when both arrive at once.
        let pending = PENDING.lock().remove(&handle).ok_or_else(|| anyhow!(UNKNOWN_HANDLE))?;

        let input_responses = match answers(&pending.input_requests, responses) {
            Ok(input_responses) => input_responses,
            Err(error) => {
                restore(handle, pending);
                return Err(error);
            }
        };
        // Answering a task's input continues a call that was already
        // authorized, so only the retry of a call takes the read-only check.
        if matches!(pending.kind, PendingKind::Call { .. })
            && !crate::tools::effective_autonomy::call_policy(&self.security).can_act()
        {
            restore(handle, pending);
            bail!("Action blocked: autonomy is read-only");
        }

        tracing::debug!(
            server = pending.server.as_str(),
            request_state = %state_digest(pending.request_state.as_ref()),
            "MCP client input answered; retrying the request"
        );
        self.refresh_runtime_state(false).await;
        match self.retry(handle, &pending, input_responses).await {
            Outcome::Answered(result) => result,
            Outcome::Unanswered(error) => {
                restore(handle, pending);
                Err(error)
            }
        }
    }

    /// Send the original request again with `input_responses` and the
    /// server's latest request state. A call or read the server answers with
    /// `input_required` again stays pending under the same `handle`.
    async fn retry(&self, handle: Uuid, pending: &Pending, input_responses: InputResponses) -> Outcome {
        let server = pending.server.as_str();
        let attached = match self.attach_peer(server).await {
            Ok(attached) => attached,
            Err(error) => return Outcome::Unanswered(error),
        };
        let request_state = pending.request_state.as_ref().map(|state| state.0.clone());
        match &pending.kind {
            PendingKind::Call { tool, arguments } => {
                let request_timeout = match self.retry_call_timeout(server, tool) {
                    Ok(request_timeout) => request_timeout,
                    Err(error) => return Outcome::Unanswered(error),
                };
                let mut params = CallToolRequestParams::new(tool.clone());
                if let Some(arguments) = arguments.clone() {
                    params = params.with_arguments(arguments);
                }
                if !input_responses.is_empty() {
                    params = params.with_input_responses(input_responses);
                }
                if let Some(request_state) = request_state {
                    params = params.with_request_state(request_state);
                }
                let _trace = super::usage::scope_tool_call(server, tool);
                let sent = send(
                    &attached,
                    server,
                    request_timeout,
                    attached.peer().call_tool_once(params),
                )
                .await;
                match sent {
                    Ok(response) => {
                        // A retry the server answers with a task is waited for
                        // inline, without the lifecycle guard.
                        drop(attached);
                        let rendered = self
                            .settle_task(render_call_response(server, response), server, false)
                            .await;
                        Outcome::Answered(settle_call_under(
                            rendered,
                            server,
                            tool.clone(),
                            arguments.clone(),
                            Some(handle),
                        ))
                    }
                    Err(outcome) => outcome,
                }
            }
            PendingKind::Task { task_id, background } => {
                let request_timeout = {
                    let state = self.state.read();
                    match Self::resolve_server(&state.effective_config, server) {
                        Ok(config) => Duration::from_millis(config.bounded_request_timeout_ms()),
                        Err(error) => return Outcome::Unanswered(error),
                    }
                };
                let keys = input_responses.keys().cloned().collect::<Vec<_>>();
                let _trace = super::usage::scope_request(server, "tasks/update");
                let sent = send(
                    &attached,
                    server,
                    Some(request_timeout),
                    attached
                        .peer()
                        .update_task(UpdateTaskParams::new(task_id.as_str(), input_responses)),
                )
                .await;
                drop(attached);
                match sent {
                    Ok(()) => {
                        tasks::note_answered(server, task_id, keys);
                        Outcome::Answered(self.resume_task(server, task_id, *background).await)
                    }
                    Err(outcome) => outcome,
                }
            }
            PendingKind::Read { uri } => {
                let request_timeout = {
                    let state = self.state.read();
                    match Self::resolve_server(&state.effective_config, server) {
                        Ok(config) => Duration::from_millis(config.bounded_request_timeout_ms()),
                        Err(error) => return Outcome::Unanswered(error),
                    }
                };
                let mut params = ReadResourceRequestParams::new(uri.clone());
                if !input_responses.is_empty() {
                    params = params.with_input_responses(input_responses);
                }
                if let Some(request_state) = request_state {
                    params = params.with_request_state(request_state);
                }
                let _trace = super::usage::scope_request(server, "resources/read");
                match send(
                    &attached,
                    server,
                    Some(request_timeout),
                    attached.peer().read_resource_once(params),
                )
                .await
                {
                    Ok(ReadResourceResponse::InputRequired(result)) => Outcome::Answered(
                        issue_under(PendingKind::Read { uri: uri.clone() }, server, result, Some(handle))
                            .map(|text| (true, text)),
                    ),
                    Ok(response) => Outcome::Answered(
                        resources::render_read_response(server, uri, response).map(|text| (true, text)),
                    ),
                    Err(outcome) => outcome,
                }
            }
        }
    }

    /// The call deadline of `server` (none unless the operator set one), after
    /// the same allow/deny check a call runs: the configuration may have
    /// changed since the first round.
    fn retry_call_timeout(&self, server: &str, tool: &str) -> anyhow::Result<Option<Duration>> {
        let state = self.state.read();
        let config = Self::resolve_server(&state.effective_config, server)?;
        if !self.call_full() && state.tool_full_only(server, config, tool) {
            bail!("Tool '{tool}' is blocked by allow/deny rules for MCP server '{server}'");
        }
        Ok(config.request_timeout_ms.map(Duration::from_millis))
    }
}

/// Run one retry request under `limit`. A JSON-RPC error is the server's
/// answer; any other failure leaves the request unanswered and resets the
/// session when the transport is gone or stuck, as the call path does.
async fn send<T, F>(
    attached: &AttachedPeer<'_>,
    server: &str,
    limit: Option<Duration>,
    request: F,
) -> Result<T, Outcome>
where
    F: std::future::Future<Output = Result<T, ServiceError>>,
{
    match within(limit, request).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) if matches!(error, ServiceError::McpError(_)) => Err(Outcome::Answered(Err(
            resources::request_error(server, attached, error.into()),
        ))),
        Ok(Err(error)) => {
            resources::reset_after_failure(attached, &error).await;
            Err(Outcome::Unanswered(resources::request_error(
                server,
                attached,
                anyhow::Error::from(error).context("the input handle stays valid"),
            )))
        }
        Err(_) => {
            resources::reset_attached(attached).await;
            Err(Outcome::Unanswered(anyhow!(
                "MCP request timed out after {} ms; the session was reset and the input handle stays valid",
                limit.map_or(0, |limit| limit.as_millis())
            )))
        }
    }
}

/// Put a pending request back under its handle.
fn restore(handle: Uuid, pending: Pending) {
    PENDING.lock().insert(handle, pending);
}

/// The `inputResponses` of a retry: the model's answer for every elicitation
/// key, checked to be an elicitation result and sent as the model wrote it,
/// and an error for every other key. A missing elicitation answer or a key
/// the server did not ask is refused, and the handle stays valid.
fn answers(requests: &InputRequests, responses: &Map<String, Value>) -> anyhow::Result<InputResponses> {
    let unknown = responses
        .keys()
        .filter(|key| !requests.contains_key(*key))
        .map(String::as_str)
        .collect::<Vec<_>>();
    if !unknown.is_empty() {
        bail!(
            "responses name keys the server did not ask: {}; the input handle stays valid",
            unknown.join(", ")
        );
    }
    let mut input_responses = InputResponses::new();
    let mut missing = Vec::new();
    for (key, request) in requests {
        let InputRequest::Elicitation(_) = request else {
            input_responses.insert(key.clone(), not_served(request));
            continue;
        };
        let Some(answer) = responses.get(key) else {
            missing.push(key.as_str());
            continue;
        };
        if let Err(error) = ElicitResult::deserialize(answer) {
            bail!(
                "response for key '{key}' is not an elicitation result \
                 ({{\"action\":\"accept\"|\"decline\"|\"cancel\",\"content\":{{...}}}}): {error}; the input handle stays valid"
            );
        }
        input_responses.insert(key.clone(), answer.clone());
    }
    if !missing.is_empty() {
        bail!(
            "responses missing for keys: {}; the input handle stays valid",
            missing.join(", ")
        );
    }
    Ok(input_responses)
}

/// The error PRX answers for an input request it does not serve.
fn not_served(request: &InputRequest) -> Value {
    json!({
        "error": {
            "code": METHOD_NOT_FOUND,
            "message": format!("PRX does not serve {} input requests", request_method(request)),
        }
    })
}

const fn request_method(request: &InputRequest) -> &'static str {
    match request {
        InputRequest::Elicitation(_) => "elicitation/create",
        InputRequest::CreateMessage(_) => "sampling/createMessage",
        InputRequest::ListRoots(_) => "roots/list",
        _ => "unknown",
    }
}

/// The text the model receives for a handle: a one-line summary, one block
/// per request key, the exact shape of the reply, and one line on retrying
/// this pending request. `again`: the server answered a retry of the same
/// handle with `input_required` once more.
fn render(handle: Uuid, server: &str, requests: &InputRequests, again: bool) -> String {
    let mut asks = Vec::new();
    let mut details = Vec::new();
    let mut example = Map::new();
    for (key, request) in requests {
        match request {
            InputRequest::Elicitation(elicit) => match &elicit.params {
                ElicitRequestParams::FormElicitationParams {
                    message,
                    requested_schema,
                    ..
                } => {
                    let schema = serde_json::to_value(requested_schema).unwrap_or(Value::Null);
                    let order = requested_schema.property_order.clone();
                    let (fields, content) = form_fields(&schema, order);
                    details.push(format!(
                        "- key \"{key}\" (form): {message}\n  fields: {}\n  schema: {schema}",
                        if fields.is_empty() {
                            "none".to_owned()
                        } else {
                            fields.join(", ")
                        }
                    ));
                    asks.extend(fields);
                    example.insert(key.clone(), json!({"action": "accept", "content": content}));
                }
                ElicitRequestParams::UrlElicitationParams { message, url, .. } => {
                    details.push(format!(
                        "- key \"{key}\" (url): {message}\n  url: {url}\n  \
                         Give the user this URL; after the user finished there, answer {{\"action\":\"accept\"}} (no content)."
                    ));
                    asks.push(format!("a visit to {url}"));
                    example.insert(key.clone(), json!({"action": "accept"}));
                }
                _ => {
                    details.push(format!(
                        "- key \"{key}\": an elicitation mode PRX does not know; answer {{\"action\":\"decline\"}}"
                    ));
                    example.insert(key.clone(), json!({"action": "decline"}));
                }
            },
            other => details.push(format!(
                "- key \"{key}\" ({}): PRX answers this request with an error; leave the key out",
                request_method(other)
            )),
        }
    }
    let summary = if asks.is_empty() {
        "nothing to fill in".to_owned()
    } else {
        asks.join(", ")
    };
    let reply = json!({"action": "respond", "handle": handle.to_string(), "responses": example});
    let lead = if again {
        "input still required"
    } else {
        "input required"
    };
    let mut text = format!(
        "{lead}: handle {handle}; server asks: {summary}\nMCP server '{server}' needs input before it can finish this request."
    );
    for detail in details {
        text.push('\n');
        text.push_str(&detail);
    }
    text.push_str(&format!(
        "\nAnswer with mcp_call {reply}. An action of \"decline\" or \"cancel\" (no content) refuses a key. \
         The handle stays valid until it is answered."
    ));
    text.push_str(&format!(
        "\nTo retry this pending request (also after an approval or a step at a URL), answer handle {handle} again; \
         calling the tool anew starts a new request."
    ));
    text
}

/// The fields of a form schema as `name (type)` labels, `required` marked,
/// and a placeholder `content` object for the reply example.
fn form_fields(schema: &Value, order: Option<Vec<String>>) -> (Vec<String>, Value) {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return (Vec::new(), json!({}));
    };
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    let names = order
        .filter(|order| order.len() == properties.len())
        .unwrap_or_else(|| properties.keys().cloned().collect());
    let mut labels = Vec::with_capacity(names.len());
    let mut content = Map::new();
    for name in names {
        let Some(property) = properties.get(&name) else {
            continue;
        };
        let kind = property
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("value")
            .to_owned();
        let placeholder = match kind.as_str() {
            "number" | "integer" => json!(0),
            "boolean" => json!(false),
            "array" => json!([]),
            _ => Value::String(format!("<{name}>")),
        };
        labels.push(if required.contains(&name.as_str()) {
            format!("{name} ({kind}, required)")
        } else {
            format!("{name} ({kind})")
        });
        content.insert(name, placeholder);
    }
    (labels, Value::Object(content))
}
