//! JSON-RPC 2.0 envelopes and ramflux bridge payloads (protocol version 1).
//!
//! Payloads the agent-host sends use `deny_unknown_fields`. prx never learns
//! nodes, gateways, or ramflux keys; these structs are the whole contract.

use super::super::rich::{
    AttachmentRef, Chat, ControlKind, Sender, SurfaceAction, SurfaceBlock, SurfaceOp, ToolEventKind, TurnError,
    TurnState,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fmt;

pub const PROTOCOL_VERSION: &str = "1";

/// Capabilities prx announces in every `bridge.hello` acknowledgement.
pub const BRIDGE_CAPABILITIES: &[&str] = &[
    "bridge_v1",
    "bridge_multi_account_v1",
    "bridge_reply_attachment_v1",
    "bridge_attachment_verify_v1",
    "bridge_named_agent_v1",
    "bridge_object_ref_v1",
    "bridge_approval_outcome_v1",
    "bridge_agent_runtime_v1",
    CAPABILITY_PROVIDER_WAITING,
    // A turn that handed over its final reply reports `done`, also by replay.
    "bridge_terminal_replay_v1",
    // A resent message is recognised at admission and starts no turn.
    "bridge_admission_dedupe_v1",
    // The channel sends no AI interaction notice; the client marks the agent.
    "bridge_client_ai_marker_v1",
    // Every approval_id is closed by one frame; pending asks end with the turn.
    "bridge_durable_approvals_v1",
    // Unacknowledged replayable frames are stored and survive a restart.
    "bridge_reply_replay_durable_v1",
    CAPABILITY_ATTACHMENT_REFUSED,
    CAPABILITY_UNSOLICITED_TURN,
    CAP_BRIDGE_GROUP_ROSTER_V1,
    CAP_BRIDGE_REPLY_MENTIONS_V1,
];

/// A host that lists this in `bridge.hello` capabilities gets `turn.status`
/// `provider_waiting` (with `wait_ms` and `retry_at`) on that connection.
pub const CAPABILITY_PROVIDER_WAITING: &str = "turn_status_provider_waiting_v1";

/// A host that lists this in `bridge.hello` capabilities gets one
/// `attachment.refused` per inbound attachment that failed verification.
pub const CAPABILITY_ATTACHMENT_REFUSED: &str = "bridge_attachment_refused_v1";

/// A host that lists this in `bridge.hello` capabilities takes unsolicited
/// agent turns: a turn with no inbound message before it (a scheduled result,
/// a child's completion notice), in a conversation the agent is a member of.
pub const CAPABILITY_UNSOLICITED_TURN: &str = "bridge_unsolicited_turn_v1";

/// A host that lists this in `bridge.hello` capabilities accepts `group.peers`
/// requests to list the current members of a group conversation.
pub const CAP_BRIDGE_GROUP_ROSTER_V1: &str = "bridge_group_roster_v1";

/// A host that lists this in `bridge.hello` capabilities accepts a `mentions`
/// list on `reply.text` frames in group conversations.
pub const CAP_BRIDGE_REPLY_MENTIONS_V1: &str = "bridge_reply_mentions_v1";

pub const METHOD_HELLO: &str = "bridge.hello";
pub const METHOD_PING: &str = "bridge.ping";
pub const METHOD_INBOUND_MESSAGE: &str = "inbound.message";
pub const METHOD_INBOUND_SURFACE: &str = "inbound.surface_action";
pub const METHOD_INBOUND_TASK: &str = "inbound.task_event";
pub const METHOD_INBOUND_CONTROL: &str = "inbound.control";
pub const METHOD_INBOUND_DELETED: &str = "inbound.message_deleted";
pub const METHOD_APPROVAL_DECISION: &str = "approval.decision";
pub const METHOD_TURN_CANCEL: &str = "turn.cancel";

pub const METHOD_REPLY_TEXT: &str = "reply.text";
pub const METHOD_REPLY_SURFACE: &str = "reply.surface";
pub const METHOD_REPLY_TASK_UPDATE: &str = "reply.task_update";
pub const METHOD_REPLY_TASK_PROPOSE: &str = "reply.task_propose";
pub const METHOD_REPLY_ATTACHMENT: &str = "reply.attachment";
pub const METHOD_REPLY_TYPING: &str = "reply.typing";
pub const METHOD_TOOL_EVENT: &str = "tool.event";
pub const METHOD_APPROVAL_REQUEST: &str = "approval.request";
pub const METHOD_APPROVAL_RESOLVED: &str = "approval.resolved";
pub const METHOD_ATTACHMENT_FETCH: &str = "attachment.fetch";
pub const METHOD_TURN_STATUS: &str = "turn.status";
pub const METHOD_ATTACHMENT_REFUSED: &str = "attachment.refused";
pub const METHOD_GROUP_PEERS: &str = "group.peers";

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("bridge frame is not valid json")]
    Json(#[source] serde_json::Error),
    #[error("bridge frame is not a json object")]
    NotObject,
    #[error("bridge frame has an unknown field")]
    UnknownField,
    #[error("jsonrpc version must be \"2.0\"")]
    Version,
    #[error("bridge frame is not a request, notification, or response")]
    Shape,
    #[error("bridge frame id is null")]
    NullId,
    #[error("{0}")]
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcId {
    Number(u64),
    String(String),
}

impl fmt::Display for RpcId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(id) => write!(f, "{id}"),
            Self::String(id) => write!(f, "{id}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcErrorBody {
    pub code: i64,
    pub message: String,
}

impl RpcErrorBody {
    #[must_use]
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Envelope {
    Request {
        id: RpcId,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: RpcId,
        body: Result<Value, RpcErrorBody>,
    },
}

/// Parse one JSON-RPC frame. The agent-host and prx both send these.
///
/// # Errors
///
/// Returns [`ProtocolError`] when the bytes are not a JSON-RPC 2.0 object.
pub fn parse_envelope(bytes: &[u8]) -> Result<Envelope, ProtocolError> {
    let value: Value = serde_json::from_slice(bytes).map_err(ProtocolError::Json)?;
    let Value::Object(map) = value else {
        return Err(ProtocolError::NotObject);
    };
    for key in map.keys() {
        if !matches!(
            key.as_str(),
            "jsonrpc" | "id" | "method" | "params" | "result" | "error"
        ) {
            return Err(ProtocolError::UnknownField);
        }
    }
    let version = map.get("jsonrpc").and_then(Value::as_str).unwrap_or("");
    if version != "2.0" {
        return Err(ProtocolError::Version);
    }
    let id = match map.get("id") {
        Some(Value::Null) => return Err(ProtocolError::NullId),
        Some(value) => Some(serde_json::from_value(value.clone()).map_err(ProtocolError::Json)?),
        None => None,
    };
    let method = map.get("method").and_then(Value::as_str).map(str::to_string);
    let params = map.get("params").cloned().unwrap_or_else(|| Value::Object(Map::new()));
    if let Some(method) = method {
        if let Some(id) = id {
            return Ok(Envelope::Request { id, method, params });
        }
        return Ok(Envelope::Notification { method, params });
    }
    let Some(id) = id else {
        return Err(ProtocolError::Shape);
    };
    if let Some(error) = map.get("error") {
        let body = serde_json::from_value(error.clone()).map_err(ProtocolError::Json)?;
        return Ok(Envelope::Response { id, body: Err(body) });
    }
    if let Some(result) = map.get("result") {
        return Ok(Envelope::Response {
            id,
            body: Ok(result.clone()),
        });
    }
    Err(ProtocolError::Shape)
}

/// Encode a request. `id` is the correlation token.
///
/// # Errors
///
/// Returns [`ProtocolError`] when `params` cannot be serialized.
pub fn encode_bridge_call(id: &RpcId, method: &str, params: &Value) -> Result<Vec<u8>, ProtocolError> {
    encode(&RequestWire {
        jsonrpc: "2.0",
        id: id.clone(),
        method,
        params,
    })
}

/// Encode a success response.
///
/// # Errors
///
/// Returns [`ProtocolError`] when `result` cannot be serialized.
pub fn encode_result(id: &RpcId, result: &Value) -> Result<Vec<u8>, ProtocolError> {
    encode(&ResultWire {
        jsonrpc: "2.0",
        id: id.clone(),
        result,
    })
}

/// Encode an error response.
///
/// # Errors
///
/// Returns [`ProtocolError`] when the error body cannot be serialized.
pub fn encode_error(id: &RpcId, error: &RpcErrorBody) -> Result<Vec<u8>, ProtocolError> {
    encode(&ErrorWire {
        jsonrpc: "2.0",
        id: id.clone(),
        error,
    })
}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, ProtocolError> {
    serde_json::to_vec(value).map_err(ProtocolError::Json)
}

#[derive(Serialize)]
struct RequestWire<'a> {
    jsonrpc: &'a str,
    id: RpcId,
    method: &'a str,
    params: &'a Value,
}

#[derive(Serialize)]
struct ResultWire<'a> {
    jsonrpc: &'a str,
    id: RpcId,
    result: &'a Value,
}

#[derive(Serialize)]
struct ErrorWire<'a> {
    jsonrpc: &'a str,
    id: RpcId,
    error: &'a RpcErrorBody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HelloAuthorization {
    Full,
    Supervised,
}

impl HelloAuthorization {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Supervised => "supervised",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeHello {
    pub protocol_version: String,
    pub agent_account_id: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// The host's autonomy ceiling. Absent means `full`.
    #[serde(default)]
    pub authorization: Option<HelloAuthorization>,
    /// Absolute path of a directory the host created for this connection,
    /// through which attachments travel as files (`bridge_object_ref_v1`).
    #[serde(default)]
    pub object_dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BridgeHelloAck {
    pub ok: bool,
    pub prx_version: String,
    pub effective_autonomy: String,
    /// Always present: [`BRIDGE_CAPABILITIES`].
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboundMessageParams {
    pub conversation_id: String,
    pub message_id: String,
    pub sender: Sender,
    pub chat: Chat,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentRef>,
    #[serde(default, rename = "reply_to")]
    pub reply_target: Option<String>,
    pub timestamp_ms: u64,
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfaceActionParams {
    pub conversation_id: String,
    pub sender: Sender,
    pub surface_id: String,
    pub version: u64,
    pub surface_hash: String,
    pub action_id: String,
    #[serde(default)]
    pub values: Value,
    pub args_hash: String,
    pub message_id: String,
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskEventParams {
    pub conversation_id: String,
    pub sender: Sender,
    pub task_id: String,
    pub version: u64,
    pub kind: String,
    #[serde(default)]
    pub body: Value,
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlParams {
    pub conversation_id: String,
    pub kind: ControlKind,
    #[serde(default)]
    pub actor: Option<Sender>,
    pub timestamp_ms: u64,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageDeletedParams {
    pub conversation_id: String,
    pub message_id: String,
    pub deleted_by: Sender,
    pub timestamp_ms: u64,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalDecisionKind {
    Approved,
    Denied,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalDecisionParams {
    pub conversation_id: String,
    pub approval_id: String,
    pub decision: ApprovalDecisionKind,
    #[serde(default)]
    pub grant_id: Option<String>,
    pub decided_by: Sender,
    pub decided_at_ms: u64,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnCancelParams {
    pub conversation_id: String,
    /// Absent: cancel the running turns of the conversation.
    #[serde(default)]
    pub turn_id: Option<String>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GroupPeersParams {
    pub conversation_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupPeerInfo {
    pub principal_id: String,
    pub display_name: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupPeersResult {
    pub peers: Vec<GroupPeerInfo>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplyTextParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub text: &'a str,
    #[serde(rename = "final")]
    pub is_final: bool,
    #[serde(rename = "reply_to", skip_serializing_if = "Option::is_none")]
    pub reply_target: Option<&'a str>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplySurfaceParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub op: SurfaceOp,
    pub surface_id: &'a str,
    pub version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_hash: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks: Option<&'a [SurfaceBlock]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actions: Option<&'a [SurfaceAction]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ops: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_delta: Option<&'a str>,
    #[serde(rename = "final", skip_serializing_if = "Option::is_none")]
    pub is_final: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_text: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskStepWire<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub state: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_me: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplyTaskUpdateParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub task_id: &'a str,
    pub version: u64,
    pub state: &'a str,
    pub steps: &'a [TaskStepWire<'a>],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_ref: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplyTaskProposeParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub task_id: &'a str,
    pub title: &'a str,
    pub steps: &'a [TaskStepWire<'a>],
}

/// One file sent to the user. `size` and `sha256` (lowercase hex) describe
/// the plain bytes. Exactly one of `bytes_b64` (inline) and `object_name` (a
/// file of that name in the connection's `object_dir`) is present.
/// `stream_id` stays reserved and is never sent.
#[derive(Debug, Clone, Serialize)]
pub struct ReplyAttachmentParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub attachment_id: &'a str,
    pub name: &'a str,
    pub mime: &'a str,
    pub size: u64,
    pub sha256: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_b64: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_name: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplyTypingParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub on: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolEventParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub kind: ToolEventKind,
    pub tool_call_id: &'a str,
    pub tool_name: &'a str,
    pub iteration: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApprovalRequestParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub approval_id: &'a str,
    pub tool_name: &'a str,
    pub arguments_redacted: &'a Value,
    pub args_hash: &'a str,
    pub risk: &'a str,
    /// `null` when the decision is awaited without expiry.
    pub expires_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rationale: Option<&'a str>,
}

/// How one ask ended, as `approval.resolved` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalOutcomeKind {
    Approved,
    Denied,
    Expired,
    Cancelled,
}

/// `approval.resolved`: the end of one ask while its turn goes on. Carries no
/// arguments, hash, sender data or free text.
#[derive(Debug, Clone, Serialize)]
pub struct ApprovalResolvedParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub approval_id: &'a str,
    pub outcome: ApprovalOutcomeKind,
    pub reason: &'a str,
}

/// The host's accepted `approval.decision`, including its own `expired`.
pub const APPROVAL_REASON_HOST_DECISION: &str = "host_decision";
/// prx reached `expires_at_ms` (only when `approval_wait_secs` is set).
pub const APPROVAL_REASON_DEADLINE: &str = "deadline";
/// The host answered `approval.request` with a JSON-RPC error.
pub const APPROVAL_REASON_REQUEST_REFUSED: &str = "request_refused";

#[derive(Debug, Clone, Serialize)]
pub struct AttachmentFetchParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub object_id: &'a str,
    pub max_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentFetchResult {
    /// Inline bytes. Absent when the host answered `object_name`.
    #[serde(default)]
    pub bytes_b64: Option<String>,
    /// A file of this name in the connection's `object_dir`.
    #[serde(default)]
    pub object_name: Option<String>,
    pub mime: String,
}

/// Why an inbound attachment was not used, as `attachment.refused` reports
/// it. A closed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum AttachmentRefusedCode {
    /// The bytes do not have the declared `size`.
    #[serde(rename = "attachment_size_mismatch")]
    SizeMismatch,
    /// The bytes do not have the declared, non-empty `sha256`.
    #[serde(rename = "attachment_digest_mismatch")]
    DigestMismatch,
    /// The host's `object_name` is not one plain file name.
    #[serde(rename = "attachment_name_invalid")]
    NameInvalid,
    /// The object file is a symlink, not a regular file, or not owned by
    /// prx's user.
    #[serde(rename = "attachment_file_refused")]
    FileRefused,
}

impl AttachmentRefusedCode {
    /// The wire code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SizeMismatch => "attachment_size_mismatch",
            Self::DigestMismatch => "attachment_digest_mismatch",
            Self::NameInvalid => "attachment_name_invalid",
            Self::FileRefused => "attachment_file_refused",
        }
    }
}

/// `attachment.refused`: one inbound attachment failed verification and was
/// not used. Sent only to a host that listed
/// [`CAPABILITY_ATTACHMENT_REFUSED`]. `object_id` is the id the host sent for
/// the attachment.
#[derive(Debug, Clone, Serialize)]
pub struct AttachmentRefusedParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub object_id: &'a str,
    pub code: AttachmentRefusedCode,
}

#[derive(Debug, Clone, Serialize)]
pub struct TurnStatusParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub state: TurnState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'a TurnError>,
    /// Present when `state` is `awaiting_approval`. This is the prx decision id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<&'a str>,
}

/// `turn.status` `provider_waiting`: the turn waits `wait_ms` for the
/// provider, until `retry_at` (UTC, RFC 3339). Sent only to a host that
/// listed [`CAPABILITY_PROVIDER_WAITING`].
#[derive(Debug, Clone, Serialize)]
pub struct ProviderWaitingParams<'a> {
    pub conversation_id: &'a str,
    pub turn_id: &'a str,
    pub state: TurnState,
    pub wait_ms: u64,
    pub retry_at: String,
}

/// Canonical JSON: object keys sorted, no insignificant whitespace.
///
/// # Errors
///
/// Returns [`ProtocolError`] when a string cannot be encoded.
pub fn canonical_json(value: &Value) -> Result<Vec<u8>, ProtocolError> {
    let mut out = Vec::new();
    write_canonical(&mut out, value)?;
    Ok(out)
}

fn write_canonical(out: &mut Vec<u8>, value: &Value) -> Result<(), ProtocolError> {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(number) => out.extend_from_slice(number.to_string().as_bytes()),
        Value::String(text) => {
            let encoded = serde_json::to_vec(text).map_err(ProtocolError::Json)?;
            out.extend_from_slice(&encoded);
        }
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_canonical(out, item)?;
            }
            out.push(b']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push(b'{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                let encoded = serde_json::to_vec(key).map_err(ProtocolError::Json)?;
                out.extend_from_slice(&encoded);
                out.push(b':');
                let child = map
                    .get(*key)
                    .ok_or_else(|| ProtocolError::Invalid("missing object key".to_string()))?;
                write_canonical(out, child)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

/// Lower-hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

/// SHA-256 of the canonical JSON of `arguments`.
///
/// # Errors
///
/// Returns [`ProtocolError`] when canonical encoding fails.
pub fn args_hash(arguments: &Value) -> Result<String, ProtocolError> {
    Ok(sha256_hex(&canonical_json(arguments)?))
}

#[must_use]
pub fn is_reply_method(method: &str) -> bool {
    method.starts_with("reply.")
}

/// JSON-RPC code for a frame that could not be parsed.
#[must_use]
pub const fn parse_error_code(error: &ProtocolError) -> i64 {
    match error {
        ProtocolError::Json(_) => -32700,
        ProtocolError::NullId
        | ProtocolError::NotObject
        | ProtocolError::UnknownField
        | ProtocolError::Version
        | ProtocolError::Shape
        | ProtocolError::Invalid(_) => -32600,
    }
}

/// Error frame with `id: null` for a frame that has no usable id.
#[must_use]
pub fn encode_null_error(code: i64, message: &str) -> Vec<u8> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": null,
        "error": {"code": code, "message": message}
    });
    serde_json::to_vec(&body).unwrap_or_else(|_| Vec::new())
}

pub fn idempotency_key(params: &Value) -> Option<String> {
    params
        .get("idempotency_key")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Validate characters of a bridge principal identifier (`sender.principal_id`,
/// `actor.principal_id`, `deleted_by.principal_id`, `decided_by.principal_id`):
/// disallows `:`, `#`, `/`, `\`, and ASCII control bytes so principal ids
/// cannot collide with session-key, owner-id, or memory-namespace delimiters.
///
/// # Errors
///
/// Returns a human-readable validation message when `value` contains a
/// forbidden character.
pub fn validate_bridge_id_chars(field: &str, value: &str) -> Result<(), String> {
    if value
        .bytes()
        .any(|byte| matches!(byte, b':' | b'#' | b'/' | b'\\') || byte < 0x20 || byte == 0x7f)
    {
        return Err(format!(
            "{field} must not contain ':', '#', '/', '\\', or control characters"
        ));
    }
    Ok(())
}

/// Validate a non-empty bridge principal identifier (`sender.principal_id`, etc.).
///
/// # Errors
///
/// Returns a human-readable validation message when `value` is empty or
/// contains `:`, `#`, `/`, `\`, or ASCII control bytes.
pub fn validate_bridge_id(field: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    validate_bridge_id_chars(field, value)
}

/// Validate characters of a Ramflux `conversation_id` (such as `dm:<id>` or
/// `group:<id>`): allows `:` while disallowing `#`, `/`, `\`, and ASCII control
/// bytes. Session-key and owner-id builders percent-encode `:` at composition
/// boundaries so `dm:<id>` and `room:e1` remain collision-free.
///
/// # Errors
///
/// Returns a human-readable validation message when `value` contains a
/// forbidden character.
pub fn validate_conversation_id_chars(field: &str, value: &str) -> Result<(), String> {
    if value
        .bytes()
        .any(|byte| matches!(byte, b'#' | b'/' | b'\\') || byte < 0x20 || byte == 0x7f)
    {
        return Err(format!(
            "{field} must not contain '#', '/', '\\', or control characters"
        ));
    }
    Ok(())
}

/// Validate a non-empty Ramflux `conversation_id` (e.g. `dm:<id>`).
///
/// # Errors
///
/// Returns a human-readable validation message when `value` is empty or
/// contains `#`, `/`, `\`, or ASCII control bytes.
pub fn validate_conversation_id(field: &str, value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    validate_conversation_id_chars(field, value)
}
