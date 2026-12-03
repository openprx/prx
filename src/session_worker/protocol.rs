mod call_context;
pub use call_context::{
    WORKER_CALL_CONTEXT_VERSION, WorkerCallContext, WorkerCallInputs, WorkerPublishedSurface, require_call_context,
};
mod operator_completion;
pub use operator_completion::OperatorWorkerCompletionEvidence;
mod ordinary_completion;
pub use ordinary_completion::OrdinaryWorkerCompletionEvidence;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub use crate::tools::capability::child::wire::{
    WorkerChildCapabilityManifest, WorkerChildCapabilityRef, WorkerDelegationAuthority,
};

/// Original PMM selection, covered by the complete worker transport signature.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerProviderSelection {
    pub provider: String,
    pub model: String,
    pub credential: crate::providers::credentials::CredentialRef,
}
impl std::fmt::Debug for WorkerProviderSelection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerProviderSelection").finish_non_exhaustive()
    }
}

/// Optional durable input evidence for an ordinary worker. Absence means
/// recording was disabled; it must never be replaced by a synthetic event ID.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerRecordedInput {
    pub event_id: String,
    pub event_mac: [u8; 32],
}

/// Ordinary process provenance, sealed in the worker-channel key domain.
/// This deliberately carries no durable parent decision/store assertion.
/// Deserialization is transport parsing only; outer worker authentication,
/// scope subset checks and each snapshot seal must precede source issuance.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerOrdinarySource {
    pub attempt_id: Option<String>,
    pub lease_epoch: Option<i64>,
    pub input: Option<WorkerRecordedInput>,
    pub provider_selection: WorkerProviderSelection,
    pub parent_source: crate::runtime::child_source::parent::ParentSourceSnapshot,
    pub provider_catalog: crate::providers::catalog::process_snapshot::ProcessProviderCatalog,
    pub parent_constraints: crate::tools::capability::child::wire::WorkerParentConstraints,
    pub capability_manifest: WorkerChildCapabilityManifest,
    pub config_generation: crate::config::generation::ProcessGenerationBinding,
    pub catalog: crate::tools::capability::catalog::process_snapshot::ProcessCatalogSnapshot,
}

impl std::fmt::Debug for WorkerOrdinarySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerOrdinarySource").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for WorkerRecordedInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerRecordedInput").finish_non_exhaustive()
    }
}

/// Root capability ceiling captured from an explicit local operator source.
/// The publication ID is a transport identity, not a parent model decision.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerOperatorPublication {
    pub publication_id: String,
    pub owner: String,
    pub workspace: String,
    pub level: crate::security::AutonomyLevel,
    pub max_cost_cents: u32,
    pub allowed: Vec<crate::tools::capability::child::wire::WorkerChildCapabilityRef>,
    pub catalog_generation: [u8; 32],
    pub seal: [u8; 32],
}

/// Transport parsing alone grants no execution authority. The receiver must
/// authenticate the channel, all snapshots, actual input and executor parity.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerOperatorSource {
    pub attempt_id: Option<String>,
    pub lease_epoch: Option<i64>,
    pub input: Option<WorkerRecordedInput>,
    pub provider_selection: WorkerProviderSelection,
    pub operator_source: crate::runtime::child_source::parent::ParentSourceSnapshot,
    pub publication: WorkerOperatorPublication,
    pub provider_catalog: crate::providers::catalog::process_snapshot::ProcessProviderCatalog,
    pub config_generation: crate::config::generation::ProcessGenerationBinding,
    pub catalog: crate::tools::capability::catalog::process_snapshot::ProcessCatalogSnapshot,
}

impl std::fmt::Debug for WorkerOperatorSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerOperatorSource").finish_non_exhaustive()
    }
}

/// A worker manifest that is not an ordinary or operator child manifest:
/// it does not decode (for example a pre-strip delegated manifest with
/// retired fields) or carries no, or both, sources.
#[derive(Debug, thiserror::Error)]
#[error("session-worker manifest is unsupported: exactly one ordinary or operator source is required")]
pub struct WorkerManifestUnsupported;

/// Manifest passed from parent `sessions_spawn` to `session-worker`.
/// Unknown fields are refused, so a pre-strip delegated manifest fails to start.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerManifest {
    #[serde(default)]
    pub parent_capability: Option<String>,
    /// Mutually exclusive with operator source authority; covered by the outer HMAC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinary_source: Option<WorkerOrdinarySource>,
    /// Explicit operator root provenance, mutually exclusive with the ordinary source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_source: Option<WorkerOperatorSource>,
    pub run_id: String,
    /// Stable logical child address, sealed by the complete manifest HMAC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_addr: Option<crate::messaging::SessionAddr>,
    pub task: String,
    /// Prior public turns of a continued child, covered by the manifest MAC.
    #[serde(default)]
    pub seed_history: Vec<crate::memory::child_sessions::ChildTurn>,
    pub provider_name: String,
    pub model: String,
    /// Selected model route, when the parent resolved a `hint:` model.
    /// The worker verifies its destination against the sealed config.
    #[serde(default)]
    pub route_hint: Option<String>,
    /// Original provider selection and final credential reference, sealed
    /// separately from `agent_id` (which controls execution identity).
    #[serde(default)]
    pub route_source_provider: Option<String>,
    #[serde(default)]
    pub route_credential: Option<crate::providers::credentials::CredentialRef>,
    /// True only when that route selected the root connection as a unit.
    /// A byte-identical route key cannot acquire the root URL by accident.
    #[serde(default)]
    pub route_uses_root_connection: bool,
    /// A direct-model child may use the root URL and rotation keys only when
    /// its parent selected the root connection, independent of key equality.
    #[serde(default)]
    pub direct_uses_root_connection: bool,
    pub temperature: f64,
    /// Explicit caller temperature, distinct from the global default; covered
    /// by the existing manifest HMAC and required to match `temperature`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature_override: Option<f64>,
    /// Canonical configuration directory selected by the parent process.
    #[serde(default)]
    pub config_dir: PathBuf,
    /// SHA-256 generation of config.toml plus every config.d TOML fragment.
    #[serde(default)]
    pub config_generation: String,
    /// Runtime configuration generation pinned by the parent turn.
    #[serde(default)]
    pub runtime_config_generation_id: Option<u64>,
    /// Stable source revision associated with the pinned runtime generation.
    #[serde(default)]
    pub runtime_config_source_revision: Option<String>,
    pub workspace_dir: PathBuf,
    /// Path-independent logical workspace identity of the parent workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub memory_db_path: PathBuf,
    #[serde(default)]
    pub memory_workspace_id: Option<String>,
    #[serde(default)]
    pub memory_strategy: Option<String>,
    /// Effective parent memory backend selected by the parent process. The
    /// worker verifies this against its sealed config generation before opening
    /// shared memory, so shared mode cannot silently fall back to SQLite.
    #[serde(default)]
    pub memory_backend: String,
    #[serde(default)]
    pub shared_memory_db_path: Option<PathBuf>,
    #[serde(default)]
    pub worker_memory_db_path: Option<PathBuf>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub persona_id: Option<String>,
    #[serde(default)]
    pub memory_event_recording: crate::memory::MemoryEventRecording,
    pub allowed_tools: Vec<String>,
    /// Tool names the spawning channel surface hides, carried across the
    /// process boundary.
    ///
    /// `allowed_tools` is the *agent's* contract and is usually empty, meaning
    /// "inherit everything". The channel surface's `channel_exclude` list is a
    /// different thing: it is the boundary between a conversation partner on an
    /// IM channel and the operations surface, and until 0.8.131 it stopped at
    /// the OS process boundary — a `mode: "process"` spawn, or a worker resumed
    /// from this manifest, got `gateway`, `config_reload`, `proxy_config`,
    /// and `nodes` back. The list is covered by the manifest
    /// capability seal, so a worker cannot be started with it stripped.
    #[serde(default)]
    pub channel_excluded_tools: Vec<String>,
    /// The direct names of a chat-lineage child (D5), filled by the parent
    /// only when it descends from a chat root and covered by the manifest
    /// seal. The worker publishes them instead of `always_include`; `None`
    /// keeps that rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_tools: Option<Vec<String>>,
    pub system_prompt: Option<String>,
    /// The named agent's skills selection (`agents.<name>.skills`): the skills
    /// the worker's prompt advertises. Absent means every skill, as before the
    /// field existed; it narrows advertising only. Covered by the manifest
    /// seal, and serialized only when set, so a manifest of an agent without
    /// a list is byte-identical to one written before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_selection: Option<Vec<String>>,
    pub identity_dir: Option<String>,
    pub scope_sender: Option<String>,
    pub scope_channel: Option<String>,
    pub scope_chat_type: Option<String>,
    pub scope_chat_id: Option<String>,
    #[serde(default)]
    pub owner_id: Option<String>,
    #[serde(default)]
    pub owner_isolated: bool,
    #[serde(default)]
    pub topic_id: Option<String>,
    #[serde(default)]
    pub parent_task_id: Option<String>,
    #[serde(default)]
    pub source_message_event_id: Option<String>,
    /// The workflow (Xin goal) id the child works for; `None` outside any
    /// workflow. Sealed with the rest of the manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    /// The workflow step the child works for; `None` outside any workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_step_id: Option<String>,
    /// The named agent the issuing turn serves (a bridge turn of the agent
    /// bound to the rf account), as its creator spelling; `None` when the
    /// parent serves none. Sealed with the rest of the manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving_agent: Option<String>,
    #[serde(default)]
    pub spawn_depth: usize,
    #[serde(default)]
    pub session_scope_key: String,
    #[serde(default)]
    pub parent_run_id: Option<String>,
    /// The top-level run the worker's run descends from (write provenance).
    #[serde(default)]
    pub root_run_id: Option<String>,
    /// Sealed remote provenance for a chained turn. Absent on local operator work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_provenance: Option<crate::messaging::InheritedProvenance>,
    #[serde(default)]
    pub compaction_config: Option<crate::config::AgentCompactionConfig>,
    /// The parent relays this worker's approval requests to the root approval
    /// surface. Sealed by the manifest HMAC, so a worker cannot turn it on; the
    /// parent sets it only with an authenticated pipe, below Full and with a
    /// relay built.
    #[serde(default)]
    pub approval_relay: bool,
    /// The parent-decided call context: identity, level, place, model and the
    /// published surface. Sealed by the manifest HMAC like every field; the
    /// worker builds its calls from it and requires it (a manifest without it
    /// fails with a protocol-version error).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_context: Option<WorkerCallContext>,
}

impl WorkerManifest {
    /// The workflow lineage this sealed manifest carries; `None` unless both
    /// ids are present and non-empty.
    pub(crate) fn workflow(&self) -> Option<crate::runtime::workflow_lineage::WorkflowLineage> {
        crate::runtime::workflow_lineage::WorkflowLineage::new(
            self.workflow_id.clone()?,
            self.workflow_step_id.clone()?,
        )
    }

    /// Seal remote provenance into this manifest. FOUNDATION API; spawn sites
    /// still pass `None` until MSG-CORE / CHILD-CAP wire a chained turn.
    pub fn seal_inherited_provenance(&mut self, provenance: crate::messaging::InheritedProvenance) {
        self.inherited_provenance = Some(provenance);
    }
}

/// The one idempotency key of the result row of a process worker run: the
/// worker's own result and its parent monitor's result both use it, so the
/// store's `UNIQUE(workspace_id, idempotency_key)` keeps exactly one row per
/// run and the first writer wins. Both writers seal the row with the run key
/// ([`seal_worker_result_payload`]); restart recovery trusts it only when that
/// seal verifies.
pub fn worker_result_key(run_id: &str) -> String {
    format!("worker:{run_id}:result")
}

/// Key of the owner-loss marker of a process run; never the result key.
pub fn worker_owner_loss_key(run_id: &str) -> String {
    format!("worker:{run_id}:owner-loss")
}

/// Domain label of the result-row seal.
const WORKER_RESULT_ROW_LABEL: &[u8] = b"worker-result-row-v1";
/// Payload field that holds the result-row seal as 64 lowercase hex digits.
const WORKER_RESULT_SEAL_FIELD: &str = "result_seal";

/// The sealed parts of a result row, built from the stored payload value, so
/// the writers and the reader cannot diverge: the label, owner, run, the
/// `success`, `cancelled` and error-presence flags, the error text (empty when
/// absent) and the stored content. `result_seal` itself is never read here.
/// `None` when the payload is not an object or has no boolean `success`.
fn with_worker_result_parts<T>(
    owner: &str,
    run: &str,
    content: &str,
    payload: &serde_json::Value,
    apply: impl FnOnce(&[&[u8]]) -> T,
) -> Option<T> {
    const fn flag(value: bool) -> &'static [u8] {
        if value { b"1" } else { b"0" }
    }
    let object = payload.as_object()?;
    let success = object.get("success")?.as_bool()?;
    let cancelled = object.get("cancelled").and_then(serde_json::Value::as_bool) == Some(true);
    let error = object.get("error").and_then(serde_json::Value::as_str);
    let parts: [&[u8]; 8] = [
        WORKER_RESULT_ROW_LABEL,
        owner.as_bytes(),
        run.as_bytes(),
        flag(success),
        flag(cancelled),
        flag(error.is_some()),
        error.unwrap_or_default().as_bytes(),
        content.as_bytes(),
    ];
    Some(apply(&parts))
}

/// Insert `result_seal` into a redacted result payload; `content` is the exact
/// stored content. The seal is an integrity check against writers of the
/// shared store that cannot read the transport secret; any process that can
/// read that secret can derive the run key and seal a row itself.
pub(crate) fn seal_worker_result_payload(
    key: &crate::security::runtime_key::DecisionKey,
    owner: &str,
    run: &str,
    content: &str,
    payload: &mut serde_json::Value,
) -> anyhow::Result<()> {
    let seal = with_worker_result_parts(owner, run, content, payload, |parts| {
        key.hmac(crate::security::runtime_key::KeyDomain::StateFingerprint, parts)
    })
    .ok_or_else(|| anyhow::anyhow!("worker result payload has no success flag"))?;
    payload
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("worker result payload is not an object"))?
        .insert(
            WORKER_RESULT_SEAL_FIELD.to_owned(),
            serde_json::Value::String(hex::encode(seal)),
        );
    Ok(())
}

/// Whether `payload.result_seal` verifies for this row, in constant time.
/// Missing or malformed -> false.
pub(crate) fn worker_result_payload_sealed(
    key: &crate::security::runtime_key::DecisionKey,
    owner: &str,
    run: &str,
    content: &str,
    payload: &serde_json::Value,
) -> bool {
    let Some(seal) = payload
        .get(WORKER_RESULT_SEAL_FIELD)
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    let mut tag = [0_u8; 32];
    if !seal.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        || hex::decode_to_slice(seal, &mut tag).is_err()
    {
        return false;
    }
    with_worker_result_parts(owner, run, content, payload, |parts| {
        key.verify_hmac(crate::security::runtime_key::KeyDomain::StateFingerprint, parts, &tag)
    })
    .unwrap_or(false)
}

/// Compute a stable generation for the complete on-disk configuration source.
///
/// Both the parent and worker call this exact implementation. File names and
/// lengths are framed before their bytes so distinct source layouts cannot hash
/// as the same concatenated byte stream.
pub fn config_source_generation(config_dir: &Path) -> anyhow::Result<String> {
    let config_path = config_dir.join("config.toml");
    crate::config::files::with_consistent_config_snapshot(&config_path, || config_source_generation_once(config_dir))
}

fn config_source_generation_once(config_dir: &Path) -> anyhow::Result<String> {
    let config_path = config_dir.join("config.toml");
    if !config_path.is_file() {
        anyhow::bail!("session-worker config source is missing: {}", config_path.display());
    }

    let mut source_paths = vec![config_path.clone()];
    source_paths.extend(crate::config::files::list_config_fragment_paths(&config_path)?);
    let mut hasher = Sha256::new();
    for path in source_paths {
        let relative = path.strip_prefix(config_dir).map_err(|error| {
            anyhow::anyhow!(
                "config source {} is outside {}: {error}",
                path.display(),
                config_dir.display()
            )
        })?;
        let relative = relative.to_string_lossy();
        let bytes = std::fs::read(&path)
            .map_err(|error| anyhow::anyhow!("failed to read config source {}: {error}", path.display()))?;
        hasher.update((relative.len() as u64).to_be_bytes());
        hasher.update(relative.as_bytes());
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(bytes);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Control frame streamed from the parent to a **running** `session-worker` on
/// stdin, one JSON object per line.
///
/// Line 1 of the worker's stdin is always the [`WorkerManifest`]; every later
/// line is one of these frames. The manifest is the only authenticated part of
/// the stream (sealed HMAC + absolute expiry, see
/// `session_worker::runner::validate_worker_capability_with_env`); control
/// frames inherit their trust from the pipe itself, which only the spawning
/// parent holds a write end of. They therefore carry no capability material and
/// can never widen what the sealed manifest already granted.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerControlFrame {
    /// Durable publication result from the parent-owned mailbox broker.
    MessageResult {
        message_id: uuid::Uuid,
        result: Result<crate::messaging::mailbox::MailboxPublished, String>,
    },
    /// Inject an operator message into the worker's running conversation.
    Steer { message: String },
    /// Parent-to-worker Data envelope (MSG-5). Types only in FOUNDATION.
    Message {
        envelope: Box<crate::messaging::PrxMessage>,
    },
    /// Answer to a worker broker call (CAP-6a). Types only in FOUNDATION.
    BrokerResult { call_id: u64, outcome: BrokerOutcome },
    /// Acknowledgement of `BrokerCancel`.
    BrokerCancelAck { call_id: u64 },
    /// Answer to a worker `ApprovalRequest`. Accepted only inside an
    /// authenticated mailbox frame.
    ApprovalDecision(super::approval::ApprovalDecisionPayload),
}

/// Worker-to-parent stdout frame. Line-delimited; the terminal `WorkerResult`
/// still follows. Reader wiring is MSG-CORE.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerOutputFrame {
    /// Worker-originated Data.
    Message {
        envelope: Box<crate::messaging::PrxMessage>,
    },
    /// Delivery ack for a parent-injected message.
    Ack {
        message_id: uuid::Uuid,
        state: crate::messaging::DeliveryState,
    },
    /// Capability broker call.
    BrokerCall {
        call_id: u64,
        capability_kind: CapabilityKind,
        name: String,
        args: serde_json::Value,
        deadline_ms: u64,
        mac: String,
    },
    /// Cancel a pending broker call.
    BrokerCancel { call_id: u64 },
    /// Ask the parent to relay one approval to the root approval surface.
    /// Accepted only inside an authenticated mailbox frame.
    ApprovalRequest(super::approval::ApprovalRequestPayload),
    /// The worker stopped waiting for its outstanding approvals.
    ApprovalWithdraw { request_id: u64 },
    /// The worker started a managed shell command in process group `pgid`.
    ///
    /// Sent once per spawn. The parent records the group for the whole run so
    /// its kill can still reach the group after the command's shell exited and
    /// its background processes were reparented to init, where a walk of the
    /// worker's process tree no longer finds them. Handled by the stdout reader
    /// itself; it never reaches a runtime frame receiver.
    ProcessGroupStarted { pgid: i32 },
}

/// Issued capability kind on a broker call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CapabilityKind {
    McpAlias,
    Wasm,
    Skill,
    Browser,
    OtherLive { name: String },
}

/// Result of a broker call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrokerOutcome {
    Ok { output: serde_json::Value },
    Err { error: BrokerError },
}

/// Broker failure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrokerError {
    NotIssued,
    Denied,
    BackendGone,
    Timeout,
    Cancelled,
    Failed { message: String },
}

/// Durable segment lookup references; consumers must verify the stored events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WorkerSegmentTerminal {
    pub terminal_id: String,
    pub event_id: String,
    pub event_digest: String,
}

/// Result returned by `session-worker` on stdout.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerResult {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denials: Vec<super::denials::WorkerDenial>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinary_completion: Option<OrdinaryWorkerCompletionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_completion: Option<OperatorWorkerCompletionEvidence>,
    pub success: bool,
    pub output: String,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_used: Option<crate::llm::route_decision::TokenUsage>,
    /// The run ended because its work was cancelled, not because it failed.
    /// `success` is still false; only the terminal classification differs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_manifest_roundtrip_json_preserves_owner_isolation() {
        let manifest = WorkerManifest {
            seed_history: Vec::new(),
            parent_capability: Some("capability".into()),
            ordinary_source: None,
            operator_source: None,
            run_id: "run-1".into(),
            task: "analyze".into(),
            provider_name: "openrouter".into(),
            model: "anthropic/claude-sonnet-4.6".into(),
            route_hint: None,
            route_source_provider: None,
            route_credential: None,
            route_uses_root_connection: false,
            direct_uses_root_connection: false,
            temperature: 0.7,
            temperature_override: None,
            config_dir: PathBuf::from("/tmp/openprx"),
            config_generation: "a".repeat(64),
            runtime_config_generation_id: Some(42),
            runtime_config_source_revision: Some("revision-42".into()),
            workspace_dir: PathBuf::from("/tmp/ws"),
            workspace_id: None,
            memory_db_path: PathBuf::from("/tmp/ws/brain.db"),
            memory_workspace_id: Some("/tmp/parent-ws".into()),
            memory_strategy: Some("shared_fabric".into()),
            memory_backend: "sqlite".into(),
            shared_memory_db_path: Some(PathBuf::from("/tmp/parent-ws/memory/brain.db")),
            worker_memory_db_path: Some(PathBuf::from("/tmp/ws/brain.db")),
            agent_id: Some("worker-agent".into()),
            persona_id: Some("persona-a".into()),
            memory_event_recording: crate::memory::MemoryEventRecording {
                enabled: true,
                record_user_messages: true,
                record_assistant_messages: true,
                record_tool_events: true,
            },
            allowed_tools: vec!["shell".into(), "file_read".into()],
            channel_excluded_tools: Vec::new(),
            direct_tools: None,
            system_prompt: None,
            skills_selection: None,
            identity_dir: Some("identity/worker".into()),
            scope_sender: Some("openprx_user".into()),
            scope_channel: Some("telegram".into()),
            scope_chat_type: Some("direct".into()),
            scope_chat_id: Some("chat-1".into()),
            owner_id: Some("owner:/tmp/parent-ws:telegram:openprx_user".into()),
            owner_isolated: true,
            topic_id: Some("topic-1".into()),
            parent_task_id: Some("run-0".into()),
            source_message_event_id: Some("msg-1".into()),
            workflow_id: None,
            workflow_step_id: None,
            serving_agent: None,
            spawn_depth: 1,
            session_scope_key: "telegram:chat-1:openprx_user".into(),
            parent_run_id: Some("run-0".into()),
            root_run_id: None,
            inherited_provenance: None,
            session_addr: None,
            compaction_config: Some(crate::config::AgentCompactionConfig::default()),
            approval_relay: false,
            call_context: None,
        };

        let json = serde_json::to_string(&manifest).expect("serialize manifest");
        let parsed: WorkerManifest = serde_json::from_str(&json).expect("deserialize manifest");

        assert_eq!(parsed.run_id, "run-1");
        assert_eq!(parsed.config_dir, PathBuf::from("/tmp/openprx"));
        assert_eq!(parsed.config_generation, "a".repeat(64));
        assert_eq!(parsed.runtime_config_generation_id, Some(42));
        assert_eq!(parsed.runtime_config_source_revision.as_deref(), Some("revision-42"));
        assert_eq!(parsed.parent_capability.as_deref(), Some("capability"));
        assert_eq!(parsed.allowed_tools.len(), 2);
        assert_eq!(parsed.memory_workspace_id.as_deref(), Some("/tmp/parent-ws"));
        assert_eq!(parsed.memory_strategy.as_deref(), Some("shared_fabric"));
        assert_eq!(parsed.memory_backend, "sqlite");
        assert_eq!(
            parsed.shared_memory_db_path.as_deref(),
            Some(PathBuf::from("/tmp/parent-ws/memory/brain.db").as_path())
        );
        assert_eq!(parsed.agent_id.as_deref(), Some("worker-agent"));
        assert_eq!(parsed.persona_id.as_deref(), Some("persona-a"));
        assert!(parsed.memory_event_recording.record_tool_events);
        assert_eq!(parsed.identity_dir.as_deref(), Some("identity/worker"));
        assert_eq!(parsed.scope_sender.as_deref(), Some("openprx_user"));
        assert_eq!(
            parsed.owner_id.as_deref(),
            Some("owner:/tmp/parent-ws:telegram:openprx_user")
        );
        assert!(parsed.owner_isolated);
        assert_eq!(parsed.topic_id.as_deref(), Some("topic-1"));
        assert_eq!(parsed.parent_task_id.as_deref(), Some("run-0"));
        assert_eq!(parsed.source_message_event_id.as_deref(), Some("msg-1"));
        assert_eq!(parsed.spawn_depth, 1);
        assert_eq!(parsed.session_scope_key, "telegram:chat-1:openprx_user".to_string());
        assert_eq!(parsed.parent_run_id.as_deref(), Some("run-0"));
        assert!(parsed.compaction_config.is_some());
    }

    #[test]
    fn worker_control_frame_is_tagged_line_json() {
        let frame = WorkerControlFrame::Steer {
            message: "pivot to X".into(),
        };
        let json = serde_json::to_string(&frame).expect("serialize control frame");
        assert!(!json.contains('\n'), "control frames must fit on a single line");
        assert_eq!(json, r#"{"kind":"steer","message":"pivot to X"}"#);
        let parsed: WorkerControlFrame = serde_json::from_str(&json).expect("deserialize control frame");
        assert_eq!(parsed, frame);
    }

    #[test]
    fn worker_control_frame_rejects_unknown_kind() {
        let error = serde_json::from_str::<WorkerControlFrame>(r#"{"kind":"exec","command":"rm"}"#).unwrap_err();
        assert!(error.to_string().contains("unknown variant"), "{error}");
    }

    fn sample_envelope() -> crate::messaging::PrxMessage {
        crate::messaging::PrxMessage {
            id: uuid::Uuid::nil(),
            idempotency: crate::messaging::IdempotencyKey::parse("0123456789abcdef").expect("test: key"),
            stream_id: Some(uuid::Uuid::nil()),
            seq: 1,
            ts: 0,
            from: crate::messaging::SessionAddr::new("i", "o", "from", None),
            to: crate::messaging::SessionAddr::new("i", "o", "to", None),
            to_pin: crate::messaging::RecipientPin {
                incarnation: uuid::Uuid::nil(),
                generation: 1,
                token: "t".into(),
            },
            in_reply_to: None,
            hop_count: 0,
            ancestry: Vec::new(),
            kind: crate::messaging::MessageKind::Data,
            body: crate::messaging::MessageBody::default(),
            origin: None,
            auth: None,
            exec: None,
            canonical_hash: None,
        }
    }

    #[test]
    fn worker_c3_frames_round_trip() {
        let control = WorkerControlFrame::Message {
            envelope: Box::new(sample_envelope()),
        };
        let json = serde_json::to_string(&control).expect("test: control json");
        assert!(json.contains("\"kind\":\"message\""));
        let parsed: WorkerControlFrame = serde_json::from_str(&json).expect("test: control parse");
        assert_eq!(parsed, control);

        let result = WorkerControlFrame::BrokerResult {
            call_id: 1,
            outcome: BrokerOutcome::Ok {
                output: serde_json::json!({"ok": true}),
            },
        };
        let parsed: WorkerControlFrame =
            serde_json::from_str(&serde_json::to_string(&result).expect("test: result")).expect("test: result parse");
        assert_eq!(parsed, result);

        let ack = WorkerControlFrame::BrokerCancelAck { call_id: 2 };
        let parsed: WorkerControlFrame =
            serde_json::from_str(&serde_json::to_string(&ack).expect("test: ack")).expect("test: ack parse");
        assert_eq!(parsed, ack);

        let output = WorkerOutputFrame::BrokerCall {
            call_id: 3,
            capability_kind: CapabilityKind::McpAlias,
            name: "search".into(),
            args: serde_json::json!({}),
            deadline_ms: 1000,
            mac: "ab".into(),
        };
        let json = serde_json::to_string(&output).expect("test: output json");
        assert!(json.contains("\"kind\":\"broker_call\""));
        assert!(json.contains("\"type\":\"mcp_alias\""));
        let parsed: WorkerOutputFrame = serde_json::from_str(&json).expect("test: output parse");
        assert_eq!(parsed, output);

        let nack = WorkerOutputFrame::Ack {
            message_id: uuid::Uuid::nil(),
            state: crate::messaging::DeliveryState::Accepted,
        };
        let parsed: WorkerOutputFrame =
            serde_json::from_str(&serde_json::to_string(&nack).expect("test: ack out")).expect("test: ack out parse");
        assert_eq!(parsed, nack);
    }

    #[test]
    fn inherited_provenance_is_sealed_into_worker_manifest() {
        let mut manifest = WorkerManifest {
            seed_history: Vec::new(),
            parent_capability: None,
            ordinary_source: None,
            operator_source: None,
            run_id: "run-1".into(),
            task: "t".into(),
            provider_name: "mock".into(),
            model: "mock".into(),
            route_hint: None,
            route_source_provider: None,
            route_credential: None,
            route_uses_root_connection: false,
            direct_uses_root_connection: false,
            temperature: 0.7,
            temperature_override: None,
            config_dir: PathBuf::from("/tmp"),
            config_generation: "0".repeat(64),
            runtime_config_generation_id: None,
            runtime_config_source_revision: None,
            workspace_dir: PathBuf::from("/tmp"),
            workspace_id: None,
            memory_db_path: PathBuf::from("/tmp/brain.db"),
            memory_workspace_id: None,
            memory_strategy: None,
            memory_backend: "sqlite".into(),
            shared_memory_db_path: None,
            worker_memory_db_path: None,
            agent_id: None,
            persona_id: None,
            memory_event_recording: crate::memory::MemoryEventRecording::default(),
            allowed_tools: Vec::new(),
            channel_excluded_tools: Vec::new(),
            direct_tools: None,
            system_prompt: None,
            skills_selection: None,
            identity_dir: None,
            scope_sender: None,
            scope_channel: None,
            scope_chat_type: None,
            scope_chat_id: None,
            owner_id: None,
            owner_isolated: false,
            topic_id: None,
            parent_task_id: None,
            source_message_event_id: None,
            workflow_id: None,
            workflow_step_id: None,
            serving_agent: None,
            spawn_depth: 0,
            session_scope_key: "s".into(),
            parent_run_id: None,
            root_run_id: None,
            inherited_provenance: None,
            session_addr: None,
            compaction_config: None,
            approval_relay: false,
            call_context: None,
        };
        let trigger = uuid::Uuid::from_u128(42);
        let provenance = crate::messaging::InheritedProvenance {
            remote: crate::messaging::RemotePeerAttr {
                issuer: "spiffe://prx".into(),
                subject: "spiffe://prx/peer".into(),
                message_id: trigger,
            },
            chain: crate::messaging::CausalChain {
                trigger,
                root: trigger,
                depth: 1,
                ancestry: Vec::new(),
            },
        };
        manifest.seal_inherited_provenance(provenance.clone());
        assert_eq!(manifest.inherited_provenance.as_ref(), Some(&provenance));
        let json = serde_json::to_value(&manifest).expect("test: json");
        assert!(json.get("inherited_provenance").is_some());
    }

    #[test]
    fn worker_result_roundtrip_json() {
        let result = WorkerResult {
            denials: Vec::new(),
            ordinary_completion: None,
            operator_completion: None,
            success: false,
            output: String::new(),
            error: Some("timeout".into()),
            tokens_used: None,
            cancelled: false,
        };

        let json = serde_json::to_string(&result).expect("serialize result");
        let parsed: WorkerResult = serde_json::from_str(&json).expect("deserialize result");

        assert!(!parsed.success);
        assert_eq!(parsed.error.as_deref(), Some("timeout"));
    }

    #[test]
    fn config_source_generation_tracks_main_and_fragments() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let config_dir = tmp.path();
        std::fs::write(config_dir.join("config.toml"), "default_temperature = 0.7\n").expect("write config.toml");
        let fragments = config_dir.join("config.d");
        std::fs::create_dir(&fragments).expect("create config.d");
        std::fs::write(fragments.join("memory.toml"), "[memory]\nbackend = \"sqlite\"\n").expect("write fragment");

        let first = config_source_generation(config_dir).expect("first generation");
        let stable = config_source_generation(config_dir).expect("stable generation");
        assert_eq!(first, stable);

        std::fs::write(fragments.join("memory.toml"), "[memory]\nbackend = \"markdown\"\n").expect("rewrite fragment");
        let changed = config_source_generation(config_dir).expect("changed generation");
        assert_ne!(first, changed);
    }
}
