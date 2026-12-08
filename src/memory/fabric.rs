use crate::memory::{
    Memory, MemoryCategory, MemoryDraft, MemoryDraftInput, MemoryEvent, MemoryEventInput, MemoryLinkInput,
    MemoryPrincipal, MemoryStoreMetadata, MemoryVisibility, MemoryWriteContext, MessageEvent, MessageEventInput,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub fn fail_fast(backend: &str, method: &str) -> anyhow::Error {
    anyhow::Error::new(crate::memory::erasure::Unsupported("fabric operation")).context(format!(
        "memory backend {backend} does not implement fabric::{method} (fail_fast)"
    ))
}

/// FIX-P1-20: extract the `document_id` of every `[document_ingest_ref] ...
/// [/document_ingest_ref]` block embedded in `content`.
///
/// The agent loop injects these markers when a large tool output is offloaded to
/// the document store. A summary/semantic memory derived from such content is
/// linked back to those documents via `memory_links`. Returns the distinct
/// document ids in first-seen order; an empty vector when no marker is present.
fn parse_document_ingest_refs(content: &str) -> Vec<String> {
    const OPEN: &str = "[document_ingest_ref]";
    const CLOSE: &str = "[/document_ingest_ref]";
    let mut ids = Vec::new();
    let mut remaining = content;
    while let Some(start) = remaining.find(OPEN) {
        let after_open = &remaining[start + OPEN.len()..];
        let Some(end) = after_open.find(CLOSE) else {
            break;
        };
        let block = &after_open[..end];
        for line in block.lines() {
            if let Some(value) = line.trim().strip_prefix("document_id:") {
                let id = value.trim();
                if !id.is_empty() && !ids.iter().any(|existing| existing == id) {
                    ids.push(id.to_string());
                }
                break;
            }
        }
        remaining = &after_open[end + CLOSE.len()..];
    }
    ids
}

pub fn fail_fast_result<T>(backend: &str, method: &str) -> anyhow::Result<T> {
    return Err(fail_fast(backend, method));
}

pub fn fail_fast_optional<T>(backend: &str, method: &str) -> anyhow::Result<Option<T>> {
    return Err(fail_fast(backend, method));
}

/// Shared memory fabric facade used by ingress points to record normalized
/// runtime events without depending on backend-specific details.
#[derive(Clone)]
pub struct MemoryFabric {
    memory: Arc<dyn Memory>,
    workspace_id: String,
    event_recording: MemoryEventRecording,
    ingress: Option<Arc<crate::runtime::ingress_recovery::IngressRecorder>>,
    /// Set by a no-recorder admission whose stable input key already exists.
    /// Reset for each admission by `with_ingress_recovery`.
    input_accepted: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct MemoryEventRecording {
    pub enabled: bool,
    pub record_user_messages: bool,
    pub record_assistant_messages: bool,
    pub record_tool_events: bool,
}

impl Default for MemoryEventRecording {
    fn default() -> Self {
        Self {
            enabled: true,
            record_user_messages: true,
            record_assistant_messages: true,
            record_tool_events: true,
        }
    }
}

/// Cursor-based SQLite-first live watcher. Postgres can keep the same public
/// contract and replace the internals with LISTEN/NOTIFY later.
pub struct MemoryEventWatcher {
    fabric: MemoryFabric,
    principal: MemoryPrincipal,
    cursor: i64,
    limit: usize,
}

#[derive(Clone)]
pub struct RuntimeAuthorityGuard {
    identity: String,
    validator: Arc<dyn Fn() -> anyhow::Result<bool> + Send + Sync>,
}

impl RuntimeAuthorityGuard {
    pub fn new(
        identity: impl Into<String>,
        validator: impl Fn() -> anyhow::Result<bool> + Send + Sync + 'static,
    ) -> Self {
        Self {
            identity: identity.into(),
            validator: Arc::new(validator),
        }
    }

    pub fn validate(&self) -> anyhow::Result<bool> {
        (self.validator)()
    }
}

impl std::fmt::Debug for RuntimeAuthorityGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RuntimeAuthorityGuard")
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl PartialEq for RuntimeAuthorityGuard {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

impl Eq for RuntimeAuthorityGuard {}

/// Common routing and ownership metadata for message-fabric writes.
#[derive(Debug, Clone)]
pub struct MessageEventScope {
    pub source: crate::memory::MessageEventSource,
    pub owner_id: Option<String>,
    pub channel: Option<String>,
    pub session_key: Option<String>,
    pub parent_session_key: Option<String>,
    pub run_id: Option<String>,
    pub parent_run_id: Option<String>,
    pub agent_id: Option<String>,
    pub persona_id: Option<String>,
    pub sender: Option<String>,
    pub recipient: Option<String>,
    pub subject: Option<crate::memory::MessageEventSubject>,
    /// The workflow (Xin goal) id of the writing run, stored in the
    /// `message_events.goal_id` column. `None` outside any workflow.
    pub goal_id: Option<String>,
    /// The workflow step of the writing run. Not a column: the row types that
    /// carry it write it as the `step_id` payload key. `None` outside any
    /// workflow.
    pub workflow_step_id: Option<String>,
    pub causation_event_id: Option<String>,
    pub correlation_id: Option<String>,
    pub attempt_id: Option<String>,
    pub lease_epoch: Option<i64>,
    pub config_generation_id: Option<u64>,
    pub config_source_revision: Option<String>,
    pub authority_guard: Option<RuntimeAuthorityGuard>,
    /// Agent partition of the writing turn (MA-01b3). `None` for unpartitioned writers.
    pub agent_partition: Option<crate::memory::AgentPartition>,
    /// Active project identity (`proj-<16hex>`) of the writing turn, if any.
    pub project_id: Option<String>,
    pub visibility: MemoryVisibility,
}

/// A sender or recipient as it is stored.
///
/// Only a model counterpart, `<provider label>/<model>` with a
/// bring-your-own label (`custom:` or `anthropic-custom:`), has its URL
/// userinfo redacted at write. Every other value is an identity (a platform
/// subject, a webhook `reply_target`) that private reads match on, so it is
/// stored exactly as given. Rows written before this existed are not
/// rewritten.
pub(crate) fn redact_provider_label(value: String) -> String {
    if crate::providers::byo_dialect_of(&value).is_none() {
        return value;
    }
    match crate::providers::redact_endpoint_userinfo(&value) {
        std::borrow::Cow::Borrowed(_) => value,
        std::borrow::Cow::Owned(redacted) => redacted,
    }
}

impl MessageEventScope {
    #[must_use]
    pub fn new(source: impl Into<crate::memory::MessageEventSource>, visibility: MemoryVisibility) -> Self {
        Self {
            source: source.into(),
            owner_id: None,
            channel: None,
            session_key: None,
            parent_session_key: None,
            run_id: None,
            parent_run_id: None,
            agent_id: None,
            persona_id: None,
            sender: None,
            recipient: None,
            subject: None,
            goal_id: None,
            workflow_step_id: None,
            causation_event_id: None,
            correlation_id: None,
            attempt_id: None,
            lease_epoch: None,
            config_generation_id: None,
            config_source_revision: None,
            authority_guard: None,
            agent_partition: None,
            project_id: None,
            visibility,
        }
    }

    #[must_use]
    pub fn with_channel(mut self, channel: impl Into<String>) -> Self {
        self.channel = Some(channel.into());
        self
    }

    #[must_use]
    pub fn with_owner_id(mut self, owner_id: impl Into<String>) -> Self {
        self.owner_id = Some(owner_id.into());
        self
    }

    #[must_use]
    pub fn with_session_key(mut self, session_key: impl Into<String>) -> Self {
        self.session_key = Some(session_key.into());
        self
    }

    #[must_use]
    pub fn with_project_id(mut self, project_id: impl Into<String>) -> Self {
        let value = project_id.into();
        let trimmed = value.trim();
        self.project_id = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        self
    }

    #[must_use]
    pub fn with_agent_id(mut self, agent_id: impl Into<String>) -> Self {
        self.agent_id = Some(agent_id.into());
        self
    }

    #[must_use]
    pub fn with_persona_id(mut self, persona_id: impl Into<String>) -> Self {
        self.persona_id = Some(persona_id.into());
        self
    }

    #[must_use]
    pub fn with_sender(mut self, sender: impl Into<String>) -> Self {
        self.sender = Some(sender.into());
        self
    }

    #[must_use]
    pub fn with_recipient(mut self, recipient: impl Into<String>) -> Self {
        self.recipient = Some(recipient.into());
        self
    }

    #[must_use]
    pub fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.run_id = Some(run_id.into());
        self
    }

    #[must_use]
    pub fn with_parent_run_id(mut self, parent_run_id: impl Into<String>) -> Self {
        self.parent_run_id = Some(parent_run_id.into());
        self
    }
}

impl MemoryFabric {
    #[must_use]
    pub fn new(memory: Arc<dyn Memory>, workspace_id: impl Into<String>) -> Self {
        Self {
            memory,
            workspace_id: workspace_id.into(),
            event_recording: MemoryEventRecording::default(),
            ingress: None,
            input_accepted: Arc::default(),
        }
    }

    #[must_use]
    pub const fn with_event_recording(mut self, event_recording: MemoryEventRecording) -> Self {
        self.event_recording = event_recording;
        self
    }

    /// Recording is on and a recovery repository is available whose key was
    /// not refused.
    pub(crate) fn records_recovery_terminal(&self) -> bool {
        // A refused recovery key keeps chat on the unrecorded-recovery path
        // (`RecoveryKeyUnavailable`: startup and chat continue). Its inputs
        // were admitted without recovery, so their terminals are written
        // without it too; choosing the recovery writer here would fail every
        // terminal on the key it cannot load.
        self.event_recording.enabled
            && self.event_recording.record_user_messages
            && self
                .memory
                .recovery_repository()
                .is_some_and(|repository| !repository.recovery_authority_refused())
    }

    pub(crate) async fn with_ingress_recovery(
        mut self,
        config: &Arc<crate::config::Config>,
        ticket: &crate::runtime::turn_cleanup::CleanupTicket,
    ) -> anyhow::Result<Self> {
        self.input_accepted = Arc::default();
        let recording = config.memory.event_recording_config();
        if self.memory.name() == "none" || !recording.enabled || !recording.record_user_messages {
            return Ok(self);
        }
        anyhow::ensure!(
            self.workspace_id == config.workspace_id(),
            "ingress fabric workspace differs from its pinned configuration"
        );
        let ownership = ticket.owner().register(tokio_util::sync::CancellationToken::new())?;
        let memory = Arc::clone(&self.memory);
        let config = Arc::clone(config);
        let (sent, received) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            #[cfg(test)]
            preparation_pause::wait(&config.workspace_dir.to_string_lossy()).await;
            let result = crate::runtime::ingress_recovery::IngressRecorder::prepare(memory, &config, &ownership).await;
            ownership.finish(result.is_ok());
            let _ = sent.send(result);
        });
        self.ingress = received
            .await
            .map_err(|_| anyhow::anyhow!("ingress preparation ended without receipt"))??;
        Ok(self)
    }
    pub(crate) fn verify_ingress_input(&self, event: &MessageEvent) -> anyhow::Result<()> {
        match &self.ingress {
            Some(ingress) => ingress.verify_receipt(event),
            None => {
                anyhow::ensure!(
                    event.raw_payload_json.is_none(),
                    "input metadata has no issued ingress verifier"
                );
                Ok(())
            }
        }
    }
    pub(crate) fn ingress_already_accepted(&self) -> bool {
        self.ingress.as_ref().map_or_else(
            || self.input_accepted.load(std::sync::atomic::Ordering::Acquire),
            |ingress| ingress.duplicate(),
        )
    }

    #[must_use]
    pub fn memory(&self) -> Arc<dyn Memory> {
        self.memory.clone()
    }

    #[must_use]
    pub fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    pub async fn record_inbound_user_message(
        &self,
        scope: MessageEventScope,
        content: impl Into<String>,
        idempotency_key: Option<String>,
        raw_payload_json: Option<String>,
    ) -> anyhow::Result<MessageEvent> {
        self.record_message_event(
            scope,
            "user",
            "message.created",
            content,
            idempotency_key,
            raw_payload_json,
        )
        .await
    }

    /// [`Self::record_inbound_user_message`] that also writes the rf attempt
    /// row in the input event's transaction (AC-1b2a). With user-message
    /// recording off no input event exists to carry it: refused
    /// ([`crate::memory::RfAdmissionRefused::Unrecorded`]), nothing written.
    pub(crate) async fn record_admitted_user_message(
        &self,
        scope: MessageEventScope,
        content: impl Into<String>,
        idempotency_key: Option<String>,
        admission: crate::memory::RfAdmission,
    ) -> anyhow::Result<MessageEvent> {
        if !self.should_record_role("user") {
            return Err(crate::memory::RfAdmissionRefused::Unrecorded.into());
        }
        let scope_project_id = scope.project_id.clone();
        let mut input = self.event_input(scope, "user", "message.created", content.into(), idempotency_key, None);
        if let Some(ingress) = &self.ingress {
            return crate::memory::project_scope::scope_turn(
                scope_project_id,
                Box::pin(ingress.append_admitting(input, admission)),
            )
            .await;
        }
        input.event_id = Some(uuid::Uuid::new_v4().to_string());
        let mem = crate::memory::project_scope::apply_project_id(&self.memory, scope_project_id.as_deref());
        mem.append_message_event_admitting(input, admission).await
    }

    /// Best-effort form of [`Self::record_inbound_user_message`] for issuers that
    /// may proceed unrecorded when the decision plane is off. Persistence trouble
    /// degrades to `Ok(None)`, but an input key that is already accepted is never
    /// swallowed: it is always returned as `AlreadyAccepted`, so no issuer can
    /// admit the same stable input twice. This is the single place that rule lives.
    pub(crate) async fn record_inbound_user_message_best_effort(
        &self,
        scope: MessageEventScope,
        content: impl Into<String>,
        idempotency_key: Option<String>,
        what: &'static str,
    ) -> anyhow::Result<Option<MessageEvent>> {
        match self
            .record_inbound_user_message(scope, content, idempotency_key, None)
            .await
        {
            Ok(event) => Ok(Some(event)),
            Err(error) if error.is::<crate::runtime::ingress_recovery::AlreadyAccepted>() => Err(error),
            // A tombstone fence that cannot load its key is a refusal, never "unrecorded, continue".
            Err(error) if error.is::<crate::memory::ingress_recovery::StableKeyFenceUnavailable>() => Err(error),
            Err(_) if self.ingress_already_accepted() => Err(crate::runtime::ingress_recovery::AlreadyAccepted.into()),
            Err(_) => {
                // The error text may embed private input; keep it out of the log.
                tracing::warn!(input = what, "input persistence is unconfirmed");
                Ok(None)
            }
        }
    }

    pub async fn record_assistant_message(
        &self,
        scope: MessageEventScope,
        content: impl Into<String>,
    ) -> anyhow::Result<MessageEvent> {
        self.record_message_event(scope, "assistant", "message.created", content, None, None)
            .await
    }

    /// Record an assistant projection with a stable idempotency key.
    ///
    /// Terminal finalization uses this form so a retry cannot append a second
    /// assistant message before the terminal commit marker is observed.
    pub async fn record_assistant_message_idempotent(
        &self,
        scope: MessageEventScope,
        content: impl Into<String>,
        idempotency_key: impl Into<String>,
    ) -> anyhow::Result<MessageEvent> {
        self.record_message_event(
            scope,
            "assistant",
            "message.created",
            content,
            Some(idempotency_key.into()),
            None,
        )
        .await
    }

    pub async fn record_tool_event(
        &self,
        scope: MessageEventScope,
        content: impl Into<String>,
        raw_payload_json: Option<String>,
    ) -> anyhow::Result<MessageEvent> {
        self.record_message_event(scope, "tool", "message.created", content, None, raw_payload_json)
            .await
    }

    /// Record a tool call or tool result row of a provider round. The event
    /// type is not `message.created`, so history loaders and the sync
    /// projection do not pick the row up as a chat message.
    pub async fn record_tool_round_event(
        &self,
        scope: MessageEventScope,
        event_type: &str,
        content: impl Into<String>,
        raw_payload_json: Option<String>,
    ) -> anyhow::Result<MessageEvent> {
        self.record_message_event(scope, "tool", event_type, content, None, raw_payload_json)
            .await
    }

    pub async fn record_worker_result(
        &self,
        scope: MessageEventScope,
        content: impl Into<String>,
        raw_payload_json: Option<String>,
    ) -> anyhow::Result<MessageEvent> {
        self.record_message_event(scope, "event", "worker.result.created", content, None, raw_payload_json)
            .await
    }

    /// Record a worker result under a stable idempotency key, so a writer
    /// that may run again (an owner-loss terminal) appends it at most once.
    pub async fn record_worker_result_idempotent(
        &self,
        scope: MessageEventScope,
        content: impl Into<String>,
        raw_payload_json: Option<String>,
        idempotency_key: impl Into<String>,
    ) -> anyhow::Result<MessageEvent> {
        self.record_message_event(
            scope,
            "event",
            "worker.result.created",
            content,
            Some(idempotency_key.into()),
            raw_payload_json,
        )
        .await
    }

    /// Append structured runtime timeline events such as RouteDecision and
    /// ProviderExecutionOutcome records into the shared message fabric.
    pub async fn record_runtime_event(
        &self,
        scope: MessageEventScope,
        event_type: &str,
        content: impl Into<String>,
        raw_payload_json: Option<String>,
    ) -> anyhow::Result<MessageEvent> {
        let payload = raw_payload_json.map_or_else(
            || Some(serde_json::json!({ "event_type": event_type }).to_string()),
            Some,
        );
        let content = format!("{} {}", event_type, content.into());
        self.record_message_event(scope, "event", event_type, content, None, payload)
            .await
    }

    /// Append a runtime event with the caller's stable transition key.
    pub async fn record_runtime_event_idempotent(
        &self,
        scope: MessageEventScope,
        event_type: &str,
        content: impl Into<String>,
        raw_payload_json: Option<String>,
        idempotency_key: impl Into<String>,
    ) -> anyhow::Result<MessageEvent> {
        let payload = raw_payload_json.map_or_else(
            || Some(serde_json::json!({ "event_type": event_type }).to_string()),
            Some,
        );
        let content = format!("{} {}", event_type, content.into());
        self.record_message_event(
            scope,
            "event",
            event_type,
            content,
            Some(idempotency_key.into()),
            payload,
        )
        .await
    }

    pub async fn record_task_event(
        &self,
        scope: MessageEventScope,
        task_id: impl Into<String>,
        event_type: impl Into<String>,
        payload_json: Option<String>,
    ) -> anyhow::Result<MemoryEvent> {
        self.append_task_event(scope, task_id.into(), event_type.into(), payload_json, None)
            .await
    }

    /// [`Self::record_task_event`] under the caller's stable `event_id`: the
    /// store keeps the first row with that id, so a writer that may run again
    /// (an owner-loss terminal finished at restart) records the event once.
    pub async fn record_task_event_once(
        &self,
        scope: MessageEventScope,
        task_id: impl Into<String>,
        event_type: impl Into<String>,
        payload_json: Option<String>,
        event_id: impl Into<String>,
    ) -> anyhow::Result<MemoryEvent> {
        self.append_task_event(
            scope,
            task_id.into(),
            event_type.into(),
            payload_json,
            Some(event_id.into()),
        )
        .await
    }

    async fn append_task_event(
        &self,
        scope: MessageEventScope,
        task_id: String,
        event_type: String,
        payload_json: Option<String>,
        event_id: Option<String>,
    ) -> anyhow::Result<MemoryEvent> {
        self.memory
            .append_memory_event(MemoryEventInput {
                agent_partition: scope.agent_partition.clone(),
                event_id,
                workspace_id: self.workspace_id.clone(),
                // C03: task lifecycle events inherit the writing scope's owner so
                // an owner-isolated reader can be told them apart.
                owner_id: scope.owner_id.clone(),
                event_type,
                subject_table: "tasks".to_string(),
                subject_id: task_id,
                session_key: scope.session_key,
                // FIX-P1-16 (#60): thread task lineage through dedicated columns so
                // child runs are queryable by parent_run_id without parsing payload_json.
                run_id: scope.run_id,
                parent_run_id: scope.parent_run_id,
                agent_id: scope.agent_id,
                persona_id: scope.persona_id,
                visibility: scope.visibility,
                payload_json,
            })
            .await
    }

    pub async fn record_xin_task_event(
        &self,
        scope: MessageEventScope,
        task_id: impl Into<String>,
        event_type: impl Into<String>,
        payload_json: Option<String>,
    ) -> anyhow::Result<MemoryEvent> {
        self.record_task_event(scope, task_id, event_type, payload_json).await
    }

    pub async fn record_cron_job_event(
        &self,
        scope: MessageEventScope,
        job_id: impl Into<String>,
        event_type: impl Into<String>,
        payload_json: Option<String>,
    ) -> anyhow::Result<MemoryEvent> {
        self.record_task_event(scope, job_id, event_type, payload_json).await
    }

    pub async fn record_semantic_memory(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        self.record_semantic_memory_from_event(key, content, category, session_id, None, None, None, None)
            .await
    }

    pub async fn record_semantic_memory_from_event(
        &self,
        key: &str,
        content: &str,
        category: MemoryCategory,
        session_id: Option<&str>,
        source_event_id: Option<&str>,
        agent_id: Option<&str>,
        persona_id: Option<&str>,
        agent_partition: Option<crate::memory::AgentPartition>,
    ) -> anyhow::Result<()> {
        let op_started = std::time::Instant::now();
        let digest_prefix = sha256_digest_prefix(content);
        let owner_id = agent_partition.as_ref().map(|partition| partition.owner_id.clone());
        if agent_partition.is_some() && session_id.is_none() {
            publish_memory_index_awareness(
                Some(&self.workspace_id),
                owner_id.as_deref(),
                session_id,
                agent_id,
                Some(key),
                crate::observability::awareness::MemoryIndexOperation::MemoryStored,
                0,
                None,
                op_started.elapsed(),
                crate::observability::awareness::MemoryIndexOutcome::Conflict,
                Some(digest_prefix),
            );
            return Err(crate::memory::AgentScopeRefused.into());
        }
        let category_label = category.to_string();
        let write_ctx = agent_partition.as_ref().map(|partition| MemoryWriteContext {
            workspace_id: Some(self.workspace_id.clone()),
            owner_id: owner_id.clone(),
            agent_partition: Some(partition.clone()),
            session_key: session_id.map(str::to_string),
            ..MemoryWriteContext::default()
        });
        let memory = crate::memory::write_provenance::apply(&self.memory);
        if let Err(err) = memory
            .store_with_context_and_metadata(
                key,
                content,
                category,
                session_id,
                write_ctx.as_ref(),
                MemoryStoreMetadata {
                    workspace_id: Some(self.workspace_id.clone()),
                    owner_id: owner_id.clone(),
                    agent_id: agent_id.map(str::to_string),
                    persona_id: persona_id.map(str::to_string),
                    source_event_id: source_event_id.map(str::to_string),
                    source: Some("semantic_promotion".to_string()),
                    topic_id: None,
                    channel: None,
                },
            )
            .await
        {
            let outcome = if err.is::<crate::memory::AgentScopeRefused>() {
                crate::observability::awareness::MemoryIndexOutcome::Conflict
            } else {
                crate::observability::awareness::MemoryIndexOutcome::Error
            };
            publish_memory_index_awareness(
                Some(&self.workspace_id),
                owner_id.as_deref(),
                session_id,
                agent_id,
                Some(key),
                crate::observability::awareness::MemoryIndexOperation::MemoryStored,
                0,
                None,
                op_started.elapsed(),
                outcome,
                Some(digest_prefix),
            );
            return Err(err);
        }
        let _event = memory
            .append_memory_event(MemoryEventInput {
                agent_partition: agent_partition.clone(),
                event_id: None,
                workspace_id: self.workspace_id.clone(),
                owner_id: owner_id.clone(),
                event_type: "memory.stored".to_string(),
                subject_table: "memories".to_string(),
                subject_id: key.to_string(),
                session_key: session_id.map(str::to_string),
                run_id: None,
                parent_run_id: None,
                agent_id: None,
                persona_id: None,
                visibility: MemoryVisibility::Workspace,
                payload_json: Some(
                    serde_json::json!({
                        "key": key,
                        "category": category_label,
                        "source_event_id": source_event_id
                    })
                    .to_string(),
                ),
            })
            .await?;

        // FIX-P1-20: a promoted memory whose content carries one or more
        // `[document_ingest_ref]` markers is derived from those source documents.
        // Record the back-references in `memory_links` so the (previously dead)
        // table captures provenance from the semantic-memory path. Linking is
        // best-effort: a backend that does not implement `link_memory_source`
        // (or a transient failure) must not fail the memory write.
        for document_id in parse_document_ingest_refs(content) {
            let link = self
                .memory
                .link_memory_source(MemoryLinkInput {
                    agent_partition: agent_partition.clone(),
                    session_key: session_id.map(str::to_string),
                    link_id: None,
                    workspace_id: self.workspace_id.clone(),
                    owner_id: agent_partition.as_ref().map(|partition| partition.owner_id.clone()),
                    memory_key: Some(key.to_string()),
                    memory_event_id: None,
                    message_event_id: source_event_id.map(str::to_string),
                    document_id: document_id.clone(),
                    chunk_id: None,
                    link_type: "derived_from".to_string(),
                    payload_json: None,
                })
                .await;
            if let Err(error) = link {
                tracing::debug!(
                    document_id = %crate::agent::diagnostics::text_class(&document_id),
                    key = %crate::agent::diagnostics::text_class(key),
                    error = %crate::agent::diagnostics::error_class(&error), "memory source link skipped (backend unsupported or transient)"
                );
            }
        }
        publish_memory_index_awareness(
            Some(&self.workspace_id),
            owner_id.as_deref(),
            session_id,
            agent_id,
            Some(key),
            crate::observability::awareness::MemoryIndexOperation::MemoryStored,
            1,
            None,
            op_started.elapsed(),
            crate::observability::awareness::MemoryIndexOutcome::Ok,
            Some(digest_prefix),
        );
        Ok(())
    }

    pub async fn create_worker_memory_draft(
        &self,
        scope: &MessageEventScope,
        worker_run_id: &str,
        key: &str,
        content: &str,
        category: MemoryCategory,
        source_event_id: Option<&str>,
        payload_json: Option<String>,
    ) -> anyhow::Result<MemoryDraft> {
        self.memory
            .create_memory_draft(MemoryDraftInput {
                agent_partition: scope.agent_partition.clone(),
                draft_id: None,
                workspace_id: self.workspace_id.clone(),
                owner_id: scope.owner_id.clone(),
                worker_run_id: worker_run_id.to_string(),
                parent_run_id: scope.parent_run_id.clone(),
                session_key: scope.session_key.clone(),
                agent_id: scope.agent_id.clone(),
                persona_id: scope.persona_id.clone(),
                key: key.to_string(),
                content: content.to_string(),
                category,
                source_event_id: source_event_id.map(str::to_string),
                visibility: scope.visibility.clone(),
                payload_json,
            })
            .await
    }

    pub async fn record_draft_merge_requested(
        &self,
        draft: &MemoryDraft,
        target_workspace_id: Option<&str>,
        agent_partition: Option<&crate::memory::AgentPartition>,
    ) -> anyhow::Result<MemoryEvent> {
        self.memory
            .append_memory_event(MemoryEventInput {
                // MA-01b5: a child worker's merge request carries its root partition.
                agent_partition: agent_partition.cloned(),
                event_id: None,
                workspace_id: target_workspace_id.unwrap_or_else(|| self.workspace_id()).to_string(),
                owner_id: draft.owner_id.clone(),
                event_type: "memory.draft.merge_requested".to_string(),
                subject_table: "memory_drafts".to_string(),
                subject_id: draft.draft_id.clone(),
                session_key: draft.session_key.clone(),
                run_id: None,
                parent_run_id: Some(draft.worker_run_id.clone()),
                agent_id: draft.agent_id.clone(),
                persona_id: draft.persona_id.clone(),
                visibility: draft.visibility.clone(),
                payload_json: Some(
                    serde_json::json!({
                        "draft_id": draft.draft_id,
                        "owner_id": draft.owner_id,
                        "worker_run_id": draft.worker_run_id,
                        "parent_run_id": draft.parent_run_id,
                        "key": draft.key,
                        "draft_workspace_id": draft.workspace_id
                    })
                    .to_string(),
                ),
            })
            .await
    }

    pub async fn merge_memory_draft(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
    ) -> anyhow::Result<Option<MemoryDraft>> {
        let started = std::time::Instant::now();
        let res = self.memory.merge_memory_draft(principal, draft_id).await;
        match &res {
            Ok(Some(draft)) => {
                publish_memory_index_awareness(
                    Some(&self.workspace_id),
                    draft.owner_id.as_deref(),
                    draft.session_key.as_deref(),
                    draft.agent_id.as_deref(),
                    Some(draft.key.as_str()),
                    crate::observability::awareness::MemoryIndexOperation::MemoryStored,
                    1,
                    None,
                    started.elapsed(),
                    crate::observability::awareness::MemoryIndexOutcome::Ok,
                    Some(sha256_digest_prefix(&draft.content)),
                );
            }
            Ok(None) => {}
            Err(err) => {
                let outcome = if err.is::<crate::memory::AgentScopeRefused>() {
                    crate::observability::awareness::MemoryIndexOutcome::Conflict
                } else {
                    crate::observability::awareness::MemoryIndexOutcome::Error
                };
                publish_memory_index_awareness(
                    Some(&self.workspace_id),
                    principal.owner_id.as_deref(),
                    principal.session_key.as_deref(),
                    principal.agent_id.as_deref(),
                    None,
                    crate::observability::awareness::MemoryIndexOperation::MemoryStored,
                    0,
                    None,
                    started.elapsed(),
                    outcome,
                    None,
                );
            }
        }
        res
    }

    pub async fn reject_memory_draft(
        &self,
        principal: &MemoryPrincipal,
        draft_id: &str,
        reason: Option<&str>,
    ) -> anyhow::Result<Option<MemoryDraft>> {
        let started = std::time::Instant::now();
        let res = self.memory.reject_memory_draft(principal, draft_id, reason).await;
        if let Ok(Some(draft)) = &res {
            crate::observability::awareness::AwarenessHub::global().purge_erased(&[
                crate::observability::awareness::ErasureTag::MemoryKey(Arc::from(sha256_digest_prefix(&draft.key))),
            ]);
            publish_memory_index_awareness(
                Some(&self.workspace_id),
                draft.owner_id.as_deref(),
                draft.session_key.as_deref(),
                draft.agent_id.as_deref(),
                None,
                crate::observability::awareness::MemoryIndexOperation::MemoryForgotten,
                1,
                None,
                started.elapsed(),
                crate::observability::awareness::MemoryIndexOutcome::Ok,
                None,
            );
        }
        res
    }

    /// Forget a memory key through the fabric, purging any awareness entries tagged with that key
    /// and emitting a metadata-only `MemoryForgotten` operational event (`AWARE-03`, `AWARE-05`).
    pub async fn forget_memory(&self, key: &str, context: Option<&MemoryWriteContext>) -> anyhow::Result<bool> {
        let started = std::time::Instant::now();
        let owner_id = context.and_then(|c| c.owner_id.as_deref());
        let session_key = context.and_then(|c| c.session_key.as_deref());
        match self.memory.forget_with_context(key, context).await {
            Ok(removed) => {
                crate::observability::awareness::AwarenessHub::global().purge_erased(&[
                    crate::observability::awareness::ErasureTag::MemoryKey(Arc::from(sha256_digest_prefix(key))),
                ]);
                publish_memory_index_awareness(
                    Some(&self.workspace_id),
                    owner_id,
                    session_key,
                    None,
                    None,
                    crate::observability::awareness::MemoryIndexOperation::MemoryForgotten,
                    u64::from(removed),
                    None,
                    started.elapsed(),
                    crate::observability::awareness::MemoryIndexOutcome::Ok,
                    Some(sha256_digest_prefix(key)),
                );
                Ok(removed)
            }
            Err(err) => {
                publish_memory_index_awareness(
                    Some(&self.workspace_id),
                    owner_id,
                    session_key,
                    None,
                    None,
                    crate::observability::awareness::MemoryIndexOperation::MemoryForgotten,
                    0,
                    None,
                    started.elapsed(),
                    crate::observability::awareness::MemoryIndexOutcome::Error,
                    None,
                );
                Err(err)
            }
        }
    }

    /// Emit a metadata-only `RetentionTrimmed` operational event (`AWARE-03`).
    pub fn record_retention_trimmed(
        workspace_id: Option<&str>,
        items_affected: u64,
        duration: std::time::Duration,
        ok: bool,
    ) {
        publish_memory_index_awareness(
            workspace_id,
            None,
            None,
            None,
            None,
            crate::observability::awareness::MemoryIndexOperation::RetentionTrimmed,
            items_affected,
            None,
            duration,
            if ok {
                crate::observability::awareness::MemoryIndexOutcome::Ok
            } else {
                crate::observability::awareness::MemoryIndexOutcome::Error
            },
            None,
        );
    }

    pub async fn poll_memory_events(
        &self,
        principal: &MemoryPrincipal,
        after_id: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<MemoryEvent>> {
        self.memory.list_memory_events_since(principal, after_id, limit).await
    }

    pub async fn poll_recent_memory_events(
        &self,
        principal: &MemoryPrincipal,
        limit: usize,
    ) -> anyhow::Result<Vec<MemoryEvent>> {
        self.memory.list_memory_events_recent(principal, limit).await
    }

    #[must_use]
    pub fn watch_memory_events(
        &self,
        principal: MemoryPrincipal,
        start_after_id: i64,
        limit: usize,
    ) -> MemoryEventWatcher {
        MemoryEventWatcher {
            fabric: self.clone(),
            principal,
            cursor: start_after_id,
            limit: limit.max(1),
        }
    }

    /// The input of one event as this fabric records it.
    fn event_input(
        &self,
        scope: MessageEventScope,
        role: &str,
        event_type: &str,
        content: String,
        idempotency_key: Option<String>,
        raw_payload_json: Option<String>,
    ) -> MessageEventInput {
        MessageEventInput {
            agent_partition: scope.agent_partition,
            event_id: None,
            idempotency_key,
            workspace_id: self.workspace_id.clone(),
            owner_id: scope.owner_id,
            source: scope.source,
            channel: scope.channel,
            session_key: scope.session_key,
            parent_session_key: scope.parent_session_key,
            run_id: scope.run_id,
            parent_run_id: scope.parent_run_id,
            agent_id: scope.agent_id,
            persona_id: scope.persona_id,
            // Callers name a model counterpart `<provider>/<model>`, and a
            // provider label may be a URL carrying `user:password@`.
            sender: scope.sender.map(redact_provider_label),
            recipient: scope.recipient.map(redact_provider_label),
            role: role.to_string(),
            event_type: event_type.to_string(),
            subject: scope.subject,
            goal_id: scope.goal_id,
            causation_event_id: scope.causation_event_id,
            correlation_id: scope.correlation_id,
            attempt_id: scope.attempt_id,
            lease_epoch: scope.lease_epoch,
            config_generation_id: scope.config_generation_id,
            config_source_revision: scope.config_source_revision,
            content,
            raw_payload_json,
            visibility: scope.visibility,
        }
    }

    /// The input of a runtime event exactly as
    /// [`Self::record_runtime_event_idempotent`] records it, for a caller that
    /// commits it together with other rows.
    pub(crate) fn runtime_event_input(
        &self,
        scope: MessageEventScope,
        event_type: &str,
        content: &str,
        raw_payload_json: String,
        idempotency_key: String,
    ) -> MessageEventInput {
        self.event_input(
            scope,
            "event",
            event_type,
            format!("{event_type} {content}"),
            Some(idempotency_key),
            Some(raw_payload_json),
        )
    }

    async fn record_message_event(
        &self,
        scope: MessageEventScope,
        role: &str,
        event_type: &str,
        content: impl Into<String>,
        idempotency_key: Option<String>,
        raw_payload_json: Option<String>,
    ) -> anyhow::Result<MessageEvent> {
        let content = content.into();
        if !self.should_record_role(role) {
            return Ok(self.synthetic_message_event(
                scope,
                role,
                event_type,
                content,
                idempotency_key,
                raw_payload_json,
            ));
        }
        let scope_project_id = scope.project_id.clone();
        let input = self.event_input(scope, role, event_type, content, idempotency_key, raw_payload_json);
        let mem = crate::memory::project_scope::apply_project_id(&self.memory, scope_project_id.as_deref());
        if role == "user" && event_type == "message.created" {
            if let Some(ingress) = &self.ingress {
                return crate::memory::project_scope::scope_turn(scope_project_id, Box::pin(ingress.append(input)))
                    .await;
            }
            if input.idempotency_key.is_some() {
                // Without a recorder the stable input key still fences admission:
                // the append names a fresh event id, so a row that already holds
                // the workspace/input key comes back with a different id. That
                // comparison runs after the backend commit, on the receipt the
                // backend returns atomically (insert and duplicate selection are
                // one transaction).
                let mut input = input;
                let event_id = uuid::Uuid::new_v4().to_string();
                input.event_id = Some(event_id.clone());
                let event = match mem.append_message_event(input).await {
                    Ok(event) => event,
                    Err(error) if error.is::<crate::memory::ingress_recovery::StableKeyTombstoned>() => {
                        self.input_accepted.store(true, std::sync::atomic::Ordering::Release);
                        return Err(crate::runtime::ingress_recovery::AlreadyAccepted.into());
                    }
                    Err(error) => return Err(error),
                };
                if event.event_id != event_id {
                    self.input_accepted.store(true, std::sync::atomic::Ordering::Release);
                    return Err(crate::runtime::ingress_recovery::AlreadyAccepted.into());
                }
                return Ok(event);
            }
        }
        mem.append_message_event(input).await
    }

    fn should_record_role(&self, role: &str) -> bool {
        if self.memory.name() == "none" || !self.event_recording.enabled {
            return false;
        }
        match role {
            "user" => self.event_recording.record_user_messages,
            "assistant" => self.event_recording.record_assistant_messages,
            "event" => true,
            "tool" | "system" => self.event_recording.record_tool_events,
            _ => true,
        }
    }

    fn synthetic_message_event(
        &self,
        scope: MessageEventScope,
        role: &str,
        event_type: &str,
        content: String,
        idempotency_key: Option<String>,
        raw_payload_json: Option<String>,
    ) -> MessageEvent {
        let now = chrono::Utc::now().to_rfc3339();
        MessageEvent {
            id: 0,
            event_id: uuid::Uuid::new_v4().to_string(),
            idempotency_key,
            workspace_id: self.workspace_id.clone(),
            owner_id: scope.owner_id,
            source: scope.source,
            channel: scope.channel,
            session_key: scope.session_key,
            parent_session_key: scope.parent_session_key,
            run_id: scope.run_id,
            parent_run_id: scope.parent_run_id,
            agent_id: scope.agent_id,
            persona_id: scope.persona_id,
            sender: scope.sender.map(redact_provider_label),
            recipient: scope.recipient.map(redact_provider_label),
            role: role.to_string(),
            event_type: event_type.to_string(),
            subject: scope.subject,
            goal_id: scope.goal_id,
            causation_event_id: scope.causation_event_id,
            correlation_id: scope.correlation_id,
            attempt_id: scope.attempt_id,
            lease_epoch: scope.lease_epoch,
            config_generation_id: scope.config_generation_id,
            config_source_revision: scope.config_source_revision,
            content,
            content_hash: None,
            raw_payload_json,
            visibility: scope.visibility,
            created_at: now.clone(),
            updated_at: now,
        }
    }
}

fn sha256_digest_prefix(raw: &str) -> String {
    use sha2::{Digest, Sha256};
    let hex_str = hex::encode(Sha256::digest(raw.as_bytes()));
    hex_str.chars().take(12).collect()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn publish_memory_index_awareness(
    workspace_id: Option<&str>,
    owner_id: Option<&str>,
    session_key: Option<&str>,
    agent_id: Option<&str>,
    memory_key_tag: Option<&str>,
    operation: crate::observability::awareness::MemoryIndexOperation,
    items_affected: u64,
    chunk_count: Option<usize>,
    duration: std::time::Duration,
    outcome: crate::observability::awareness::MemoryIndexOutcome,
    content_digest_prefix: Option<String>,
) {
    use crate::observability::awareness::{
        AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, ErasureTag, MemoryIndexSnapshot,
        RedactedOperationalState,
    };
    let mut scope = match (workspace_id, owner_id) {
        (Some(ws), Some(owner)) if !owner.is_empty() => AwarenessEntityScope::for_owner(ws, owner),
        (ws, _) => AwarenessEntityScope::system_global(ws.map(Arc::from)),
    };
    if let Some(sk) = session_key.filter(|s| !s.is_empty()) {
        let sk_arc: Arc<str> = Arc::from(sk);
        scope = scope
            .with_session(Arc::clone(&sk_arc))
            .with_erasure_tag(ErasureTag::Session(sk_arc));
    }
    if let Some(ag) = agent_id.filter(|s| !s.is_empty()) {
        let ag_arc: Arc<str> = Arc::from(ag);
        scope = scope
            .with_agent(Arc::clone(&ag_arc))
            .with_erasure_tag(ErasureTag::Agent(ag_arc));
    }
    let key_digest = memory_key_tag.filter(|s| !s.is_empty()).map(sha256_digest_prefix);
    if let Some(digest) = key_digest.as_deref() {
        scope = scope.with_erasure_tag(ErasureTag::MemoryKey(Arc::from(digest)));
    }
    let entity_id = key_digest.map_or_else(
        || format!("memory_index:{operation:?}").to_ascii_lowercase(),
        |digest| format!("memory:{digest}"),
    );
    let duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
    let snap = MemoryIndexSnapshot {
        operation,
        items_affected,
        chunk_count,
        duration_ms,
        outcome,
        content_digest_prefix,
    };
    AwarenessHub::global().publish(
        AwarenessPublishInput::new("memory", entity_id, scope, RedactedOperationalState::MemoryIndex(snap))
            .without_coalesce(),
    );
}

impl MemoryEventWatcher {
    #[must_use]
    pub const fn cursor(&self) -> i64 {
        self.cursor
    }

    pub async fn poll_next(&mut self) -> anyhow::Result<Vec<MemoryEvent>> {
        let events = self
            .fabric
            .poll_memory_events(&self.principal, self.cursor, self.limit)
            .await?;
        if let Some(last) = events.last() {
            self.cursor = last.id;
        }
        Ok(events)
    }
}

/// Test seam: hold the next ingress preparation of one workspace inside its
/// owned task, before it touches the store, so a test can end the awaiting
/// caller while preparation is still pending.
#[cfg(test)]
pub(crate) mod preparation_pause {
    use std::collections::HashMap;
    use std::sync::LazyLock;
    use tokio::sync::oneshot;

    type Gate = (oneshot::Sender<()>, oneshot::Receiver<()>);
    static GATES: LazyLock<parking_lot::Mutex<HashMap<String, Gate>>> = LazyLock::new(Default::default);

    /// Pause the next preparation for `workspace`. The first receiver resolves
    /// once preparation is held; dropping or sending on the sender releases it.
    pub(crate) fn install(workspace: &str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached_tx, reached_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        GATES.lock().insert(workspace.to_owned(), (reached_tx, release_rx));
        (reached_rx, release_tx)
    }

    pub(super) async fn wait(workspace: &str) {
        let gate = GATES.lock().remove(workspace);
        if let Some((reached, release)) = gate {
            let _ = reached.send(());
            let _ = release.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::SqliteMemory;
    use tempfile::TempDir;

    #[tokio::test]
    async fn none_memory_skips_recording_and_ingress_with_enabled_configuration() {
        let workspace = TempDir::new().unwrap();
        let mut config = crate::config::Config::default();
        config.workspace_dir = workspace.path().to_owned();
        config.memory.backend = "sqlite".to_string();
        let config = Arc::new(config);
        let owner = Arc::new(crate::runtime::turn_cleanup::CleanupTracker::default());
        let ticket = owner.register(tokio_util::sync::CancellationToken::new()).unwrap();
        let memory: Arc<dyn Memory> = Arc::new(crate::memory::NoneMemory::new());
        let fabric = MemoryFabric::new(memory, workspace.path().to_string_lossy())
            .with_event_recording(config.memory.event_recording_config())
            .with_ingress_recovery(&config, &ticket)
            .await
            .unwrap();

        assert!(fabric.ingress.is_none());
        let event = fabric
            .record_inbound_user_message(
                MessageEventScope::new("chat", MemoryVisibility::Workspace),
                "message body",
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(event.id, 0);
        assert_eq!(event.role, "user");
        assert_eq!(event.content, "message body");
        ticket.finish(true);
        owner
            .drain(tokio::time::Instant::now() + std::time::Duration::from_secs(5))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn fabric_records_inbound_user_message_to_sqlite() {
        let tmp = TempDir::new().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let fabric = MemoryFabric::new(memory.clone(), "workspace-a");

        let event = fabric
            .record_inbound_user_message(
                MessageEventScope::new("chat", MemoryVisibility::Workspace)
                    .with_owner_id("owner:workspace-a:terminal:local-user")
                    .with_channel("terminal")
                    .with_session_key("chat:1")
                    .with_sender("local-user"),
                "hello fabric",
                Some("chat:1:msg:1".to_string()),
                None,
            )
            .await
            .unwrap();

        assert_eq!(event.workspace_id, "workspace-a");
        assert_eq!(event.owner_id.as_deref(), Some("owner:workspace-a:terminal:local-user"));
        assert_eq!(event.source, "chat");
        assert_eq!(event.role, "user");
        assert_eq!(event.content, "hello fabric");

        let visible = memory
            .list_message_events_since(
                &crate::memory::MemoryPrincipal {
                    require_owner_match: false,
                    workspace_id: "workspace-a".to_string(),
                    agent_id: None,
                    persona_id: None,
                    session_key: Some("chat:1".to_string()),
                    channel: Some("terminal".to_string()),
                    sender: Some("local-user".to_string()),
                    owner_id: None,
                    legacy_session_key: None,
                    agent_partition: None,
                },
                0,
                10,
            )
            .await
            .unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(
            visible.first().map(|event| event.content.as_str()),
            Some("hello fabric")
        );
        assert_eq!(
            visible.first().and_then(|event| event.owner_id.as_deref()),
            Some("owner:workspace-a:terminal:local-user")
        );
    }

    #[tokio::test]
    async fn fabric_semantic_memory_uses_existing_store_path() {
        let tmp = TempDir::new().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let fabric = MemoryFabric::new(memory.clone(), "workspace-a");

        fabric
            .record_semantic_memory("fact-key", "durable fact", MemoryCategory::Core, None)
            .await
            .unwrap();

        let entry = memory.get("fact-key").await.unwrap().unwrap();
        assert_eq!(entry.content, "durable fact");

        let events = memory
            .list_memory_events_since(
                &crate::memory::MemoryPrincipal {
                    require_owner_match: false,
                    workspace_id: "workspace-a".to_string(),
                    agent_id: None,
                    persona_id: None,
                    session_key: None,
                    channel: None,
                    sender: None,
                    owner_id: None,
                    legacy_session_key: None,
                    agent_partition: None,
                },
                0,
                10,
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events.first().map(|event| event.event_type.as_str()),
            Some("memory.stored")
        );
        assert_eq!(events.first().map(|event| event.subject_id.as_str()), Some("fact-key"));
    }

    #[tokio::test]
    async fn fabric_semantic_memory_records_source_event_payload() {
        let tmp = TempDir::new().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let fabric = MemoryFabric::new(memory.clone(), "workspace-a");

        fabric
            .record_semantic_memory_from_event(
                "fact-with-source",
                "durable fact",
                MemoryCategory::Core,
                Some("chat:1"),
                Some("message-event-1"),
                Some("agent-a"),
                Some("persona-a"),
                None,
            )
            .await
            .unwrap();

        let events = memory
            .list_memory_events_since(
                &crate::memory::MemoryPrincipal {
                    require_owner_match: false,
                    workspace_id: "workspace-a".to_string(),
                    agent_id: Some("agent-a".to_string()),
                    persona_id: Some("persona-a".to_string()),
                    session_key: Some("chat:1".to_string()),
                    channel: None,
                    sender: None,
                    owner_id: None,
                    legacy_session_key: None,
                    agent_partition: None,
                },
                0,
                10,
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events.first().map(|event| event.event_type.as_str()),
            Some("memory.stored")
        );
        assert!(
            events
                .first()
                .and_then(|event| event.payload_json.as_deref())
                .unwrap_or_default()
                .contains("\"source_event_id\":\"message-event-1\"")
        );
    }

    #[tokio::test]
    async fn fabric_worker_draft_records_merge_request_event() {
        let tmp = TempDir::new().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let fabric = MemoryFabric::new(memory.clone(), "workspace-a");
        let scope = MessageEventScope::new("session_worker", MemoryVisibility::Workspace)
            .with_session_key("session-a")
            .with_run_id("run-worker")
            .with_parent_run_id("run-parent")
            .with_agent_id("agent-a")
            .with_persona_id("persona-a");

        let draft = fabric
            .create_worker_memory_draft(
                &scope,
                "run-worker",
                "draft-key",
                "draft content",
                MemoryCategory::Conversation,
                Some("event-1"),
                None,
            )
            .await
            .unwrap();
        fabric
            .record_draft_merge_requested(&draft, Some("workspace-a"), None)
            .await
            .unwrap();

        let events = memory
            .list_memory_events_since(
                &crate::memory::MemoryPrincipal {
                    require_owner_match: false,
                    workspace_id: "workspace-a".to_string(),
                    agent_id: Some("agent-a".to_string()),
                    persona_id: Some("persona-a".to_string()),
                    session_key: Some("session-a".to_string()),
                    channel: None,
                    sender: None,
                    owner_id: None,
                    legacy_session_key: None,
                    agent_partition: None,
                },
                0,
                10,
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(
            events.first().map(|event| event.event_type.as_str()),
            Some("memory.draft.created")
        );
        assert_eq!(
            events.get(1).map(|event| event.event_type.as_str()),
            Some("memory.draft.merge_requested")
        );
        assert_eq!(
            events.get(1).map(|event| event.subject_id.as_str()),
            Some(draft.draft_id.as_str())
        );
    }

    #[tokio::test]
    async fn memory_event_watcher_polls_and_advances_cursor() {
        let tmp = TempDir::new().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let fabric = MemoryFabric::new(memory.clone(), "workspace-a");
        let principal = crate::memory::MemoryPrincipal {
            require_owner_match: false,
            workspace_id: "workspace-a".to_string(),
            agent_id: None,
            persona_id: None,
            session_key: Some("chat:1".to_string()),
            channel: Some("terminal".to_string()),
            sender: Some("local-user".to_string()),
            owner_id: None,
            legacy_session_key: None,
            agent_partition: None,
        };
        let mut watcher = fabric.watch_memory_events(principal, 0, 10);

        fabric
            .record_inbound_user_message(
                MessageEventScope::new("chat", MemoryVisibility::Workspace)
                    .with_channel("terminal")
                    .with_session_key("chat:1")
                    .with_sender("local-user"),
                "watch this",
                None,
                None,
            )
            .await
            .unwrap();

        let first = watcher.poll_next().await.unwrap();
        assert_eq!(first.len(), 1);
        let first_event_id = first.first().map(|event| event.id).unwrap_or_default();
        assert_eq!(
            first.first().map(|event| event.event_type.as_str()),
            Some("message.created")
        );
        assert_eq!(watcher.cursor(), first_event_id);

        let second = watcher.poll_next().await.unwrap();
        assert!(second.is_empty());
        assert_eq!(watcher.cursor(), first_event_id);
    }

    #[tokio::test]
    async fn fabric_event_recording_can_disable_message_log_writes() {
        let tmp = TempDir::new().unwrap();
        let memory: Arc<dyn Memory> = Arc::new(SqliteMemory::new(tmp.path()).unwrap());
        let fabric = MemoryFabric::new(memory.clone(), "workspace-a").with_event_recording(MemoryEventRecording {
            enabled: false,
            ..MemoryEventRecording::default()
        });

        let event = fabric
            .record_inbound_user_message(
                MessageEventScope::new("chat", MemoryVisibility::Workspace)
                    .with_channel("terminal")
                    .with_session_key("chat:1"),
                "should not persist",
                Some("chat:1:msg:1".to_string()),
                None,
            )
            .await
            .unwrap();

        assert_eq!(event.id, 0);
        assert_eq!(event.content, "should not persist");

        let visible = memory
            .list_message_events_since(
                &crate::memory::MemoryPrincipal {
                    require_owner_match: false,
                    workspace_id: "workspace-a".to_string(),
                    agent_id: None,
                    persona_id: None,
                    session_key: Some("chat:1".to_string()),
                    channel: Some("terminal".to_string()),
                    sender: None,
                    owner_id: None,
                    legacy_session_key: None,
                    agent_partition: None,
                },
                0,
                10,
            )
            .await
            .unwrap();
        assert!(visible.is_empty());
    }

    #[tokio::test]
    async fn semantic_promotion_stamps_store_event_and_link_or_refuses_named() {
        use crate::config::agent_name::AgentName;
        use crate::memory::{AgentPartition, AgentScopeRefused, DocumentIngestInput, MemoryVisibility, PartitionKey};
        use rusqlite::{Connection, params};

        let tmp = TempDir::new().unwrap();
        let memory = SqliteMemory::new(tmp.path()).unwrap();
        let memory: Arc<dyn Memory> = Arc::new(memory);
        let workspace = "workspace-a";
        let owner = "prx_owner";
        let session = "sess-1";
        const REV: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        const UX: &str = "00000000-0000-4000-8000-0000000000a1";
        const SX: &str = "00000000-0000-4000-8000-0000000000c1";
        let conn = Connection::open(tmp.path().join("memory/brain.db")).unwrap();
        conn.execute(
            "INSERT INTO agent_incarnations VALUES (?1, ?2, 'n:x', ?3, 'active', ?4)",
            params![workspace, owner, UX, REV],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_scopes VALUES (?1, ?2, ?3, ?4, 'n:x', ?5, 1)",
            params![SX, workspace, owner, session, UX],
        )
        .unwrap();
        let named = AgentPartition {
            workspace_id: workspace.to_owned(),
            owner_id: owner.to_owned(),
            key: PartitionKey::Named {
                name: AgentName::parse("x").unwrap(),
                incarnation: UX.parse().unwrap(),
            },
        };
        memory
            .ingest_document(DocumentIngestInput {
                agent_partition: Some(named.clone()),
                document_id: Some("doc-promo".into()),
                workspace_id: workspace.to_owned(),
                owner_id: Some(owner.to_owned()),
                topic_id: None,
                task_id: None,
                source_message_event_id: None,
                source_kind: "test".into(),
                source_uri: None,
                title: Some("promo".into()),
                content: "source document".into(),
                mime_type: Some("text/plain".into()),
                visibility: MemoryVisibility::Workspace,
                metadata_json: None,
                session_key: Some(session.to_owned()),
                agent_id: None,
                persona_id: None,
            })
            .await
            .unwrap();
        let fabric = MemoryFabric::new(memory.clone(), workspace);
        let marker = "[document_ingest_ref]\ndocument_id: doc-promo\n[/document_ingest_ref]";
        fabric
            .record_semantic_memory_from_event(
                "semantic-x",
                marker,
                MemoryCategory::Core,
                Some(session),
                None,
                None,
                None,
                Some(named.clone()),
            )
            .await
            .unwrap();
        let mem_scope: Option<String> = conn
            .query_row("SELECT ma_scope_id FROM memories WHERE key = 'semantic-x'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            mem_scope.as_deref(),
            Some(SX),
            "promoted memories row carries X's scope"
        );
        let event_scope: Option<String> = conn
            .query_row(
                "SELECT ma_scope_id FROM memory_events WHERE subject_id = 'semantic-x' AND event_type = 'memory.stored'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            event_scope.as_deref(),
            Some(SX),
            "promoted memory_events row carries X's scope"
        );
        let link_scope: Option<String> = conn
            .query_row(
                "SELECT ma_scope_id FROM memory_links WHERE document_id = 'doc-promo'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(link_scope.as_deref(), Some(SX), "memory_links row carries X's scope");

        let refused = fabric
            .record_semantic_memory_from_event(
                "semantic-refused",
                "no session",
                MemoryCategory::Core,
                None,
                None,
                None,
                None,
                Some(named),
            )
            .await
            .expect_err("test: Named without session_key");
        assert!(
            refused.downcast_ref::<AgentScopeRefused>().is_some(),
            "Named without session: {refused:#}"
        );
        let missing: i64 = conn
            .query_row(
                "SELECT count(*) FROM memories WHERE key = 'semantic-refused'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(missing, 0, "refused Named promotion writes nothing");
    }
}
