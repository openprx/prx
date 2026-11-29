//! MCP multi round-trip requests (protocol 2026-07-28): a server may answer
//! `tools/call` or `resources/read` with `input_required` instead of a result.
//!
//! PRX hands the server's questions to the model as a tool result that names
//! a handle. The model answers with `mcp_call action=respond`, and PRX retries
//! the original request (same server, same tool and arguments, or same URI)
//! with the model's `inputResponses` and the server's `requestState` exactly
//! as received. No PRX prompt or confirmation is added.
//!
//! - A pending request lives in a process-wide map until it is answered or the
//!   process ends. There is no expiry and no cap. Handles are random UUIDs and
//!   are not bound to the calling session: whoever holds the handle may answer.
//! - A handle is consumed when the server answers the retry (with a result, a
//!   new `input_required` that gets a new handle, or a JSON-RPC error). When
//!   the retry gets no answer (connect failure, transport failure, timeout) or
//!   the model's reply is malformed, the handle stays valid.
//! - Sampling and roots requests (deprecated) are answered by PRX with an error
//!   for their key; the model answers only elicitation requests.
//! - `requestState` may encode server secrets. It is held in a type without
//!   `Debug` or `Display`, and is never rendered, logged or returned.

use anyhow::bail;
use parking_lot::Mutex;
use rmcp::model::{ElicitRequestParams, InputRequest, InputRequests, InputRequiredResult, JsonObject};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;
use uuid::Uuid;

/// The request a pending handle retries.
pub(super) enum PendingKind {
    /// A `tools/call` of `tool` with exactly these arguments.
    Call {
        tool: String,
        arguments: Option<JsonObject>,
    },
    /// A `resources/read` of `uri`.
    Read { uri: String },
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
    match result {
        Err(error) => match error.downcast::<InputRequiredSignal>() {
            Ok(signal) => issue(PendingKind::Call { tool, arguments }, server, signal.0).map(|text| (true, text)),
            Err(error) => Err(error),
        },
        done @ Ok(_) => done,
    }
}

/// Keep `result` under a new handle and render what the server asks.
pub(super) fn issue(kind: PendingKind, server: &str, result: InputRequiredResult) -> anyhow::Result<String> {
    let input_requests = result.input_requests.unwrap_or_default();
    let request_state = result.request_state.map(RequestState);
    if input_requests.is_empty() && request_state.is_none() {
        bail!("MCP server '{server}' asked for client input without any request or request state");
    }
    let handle = Uuid::new_v4();
    let text = render(handle, server, &input_requests);
    tracing::debug!(
        server = server,
        requests = input_requests.len(),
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

const fn request_method(request: &InputRequest) -> &'static str {
    match request {
        InputRequest::Elicitation(_) => "elicitation/create",
        InputRequest::CreateMessage(_) => "sampling/createMessage",
        InputRequest::ListRoots(_) => "roots/list",
        _ => "unknown",
    }
}

/// The text the model receives for a new handle: a one-line summary, one
/// block per request key, and the exact shape of the reply.
fn render(handle: Uuid, server: &str, requests: &InputRequests) -> String {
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
                        if fields.is_empty() { "none".to_owned() } else { fields.join(", ") }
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
    let mut text = format!(
        "input required: handle {handle}; server asks: {summary}\nMCP server '{server}' needs input before it can finish this request."
    );
    for detail in details {
        text.push('\n');
        text.push_str(&detail);
    }
    text.push_str(&format!(
        "\nAnswer with mcp_call {reply}. An action of \"decline\" or \"cancel\" (no content) refuses a key. \
         The handle stays valid until it is answered."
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
