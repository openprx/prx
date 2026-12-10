//! Channel-owned input provenance after transport admission. Model admission
//! remains separate and follows smart-group suppression.

pub(super) mod admitted_turn;
pub(super) mod publication_slot;
use super::rich::RichChannel;
use crate::config::ConfigGeneration;
use crate::memory::{Memory, MessageEvent};
use crate::runtime::envelope::RuntimeEnvelope;
use anyhow::Context;
use std::sync::Arc;

/// The text a channel message is stored as: neutralised like fresh input,
/// its secrets masked. The turn itself runs on the message as delivered.
pub(in crate::channels) fn stored_input(content: &str) -> std::borrow::Cow<'_, str> {
    crate::runtime::turn_source::persisted_input(
        crate::tools::capability::turn_state::TurnSurfaceKind::Channel,
        content,
    )
}

/// Whether `message` belongs to a Ramflux bridge group conversation.
pub(in crate::channels) fn is_bridge_group_message(message: &super::traits::ChannelMessage) -> bool {
    super::ramflux::is_bridge_channel(&message.channel)
        && super::chat_kind_from_message(message) == super::ChatKind::Group
}

/// Percent-encode `%`, `:`, and `#` when embedding a bridge `conversation_id`
/// into a colon-delimited session or owner key so identifiers like `dm:<id>` or
/// `room1:e1` remain injective and never collide with key delimiters.
pub(in crate::channels) fn encode_bridge_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '%' => out.push_str("%25"),
            ':' => out.push_str("%3A"),
            '#' => out.push_str("%23"),
            other => out.push(other),
        }
    }
    out
}

/// Shared owner id for all members of a bridge group conversation.
pub(in crate::channels) fn group_owner_id(workspace_id: &str, channel: &str, conversation_id: &str) -> String {
    let encoded = encode_bridge_component(conversation_id);
    format!("owner:{workspace_id}:{channel}:#group:{encoded}")
}

/// Shared session key for a bridge group conversation at `epoch`.
pub(in crate::channels) fn group_session_key(channel: &str, conversation_id: &str, epoch: u64) -> String {
    let encoded = encode_bridge_component(conversation_id);
    if epoch == 0 {
        format!("channel:{channel}:#group:{encoded}")
    } else {
        format!("channel:{channel}:#group:{encoded}:e{epoch}")
    }
}

/// Derive the conversation key using an explicit bridge group history epoch.
pub(in crate::channels) fn conversation_key_with_epoch(
    message: &super::traits::ChannelMessage,
    group_epoch: u64,
) -> super::ConversationKey {
    if is_bridge_group_message(message) {
        let canonical = group_session_key(&message.channel, &message.reply_target, group_epoch);
        return super::ConversationKey {
            legacy: canonical.clone(),
            canonical,
        };
    }
    super::ConversationKey::from_message(message)
}

/// Derive the conversation key for a channel message, using the shared group
/// history session key (and current `/new` epoch) for Ramflux group chats.
pub(in crate::channels) fn conversation_key(
    ctx: &super::ChannelRuntimeContext,
    message: &super::traits::ChannelMessage,
) -> super::ConversationKey {
    let epoch = if is_bridge_group_message(message) {
        ctx.channels_by_name
            .get(&message.channel)
            .and_then(|channel| channel.as_rich())
            .map_or(0, |rich| rich.group_history_epoch(&message.reply_target))
    } else {
        0
    };
    conversation_key_with_epoch(message, epoch)
}

// A bridge conversation is an independent runtime session even when its
// sender has another conversation open in the same account.
fn source_session_key(message: &super::traits::ChannelMessage, key: &super::ConversationKey) -> String {
    if super::ramflux::is_bridge_channel(&message.channel) {
        key.canonical.clone()
    } else {
        key.legacy.clone()
    }
}

/// Build the runtime envelope for a channel message (shared by both mentioned
/// turns and context-only bridge group posts so all group rows share the same
/// session key and owner id while preserving per-sender attribution).
pub(in crate::channels) fn bridge_envelope(
    workspace_id: &str,
    generation: &Arc<ConfigGeneration>,
    message: &super::traits::ChannelMessage,
    key: &super::ConversationKey,
    run_id: &str,
) -> RuntimeEnvelope {
    let session_key = source_session_key(message, key);
    let mut envelope = RuntimeEnvelope::channel_with_session(
        workspace_id.to_owned(),
        session_key,
        message.channel.clone(),
        message.sender.clone(),
        message.reply_target.clone(),
        super::channel_message_visibility(message),
    )
    .with_run_id(run_id)
    .with_config_generation(generation);
    if is_bridge_group_message(message) {
        envelope = envelope.with_owner_id(group_owner_id(workspace_id, &message.channel, &message.reply_target));
    }
    if let Some(topic_id) = message
        .thread_ts
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        envelope = envelope.with_topic_id(topic_id);
    }
    envelope
}

pub(super) struct ChannelSourceReceipt {
    envelope: RuntimeEnvelope,
    input: Arc<str>,
    generation: Arc<ConfigGeneration>,
    chat_type: String,
    pub(super) message_id: String,
    pub(super) current_input_key: String,
}

pub(super) struct ChannelAdmissionGuard {
    source: Option<Arc<ChannelSourceReceipt>>,
    fabric: crate::memory::MemoryFabric,
    ticket: Option<crate::runtime::turn_cleanup::CleanupTicket>,
    pending: Option<bool>,
}
impl ChannelAdmissionGuard {
    pub(super) fn finish_without_decision(mut self) {
        self.source = None;
        if let Some(ticket) = self.ticket.take() {
            ticket.finish(true);
        }
    }

    pub(super) fn take_terminal_ticket(&mut self) -> anyhow::Result<crate::runtime::turn_cleanup::CleanupTicket> {
        anyhow::ensure!(self.pending.is_none(), "channel admission failure is already pending");
        let ticket = self.ticket.take().context("channel admission cleanup ticket missing")?;
        self.source = None;
        Ok(ticket)
    }

    pub(super) async fn finish_failure(&mut self, cancelled: bool) -> anyhow::Result<()> {
        anyhow::ensure!(self.pending.is_none(), "channel admission failure is already pending");
        self.pending = Some(cancelled);
        let result = self
            .source
            .as_ref()
            .context("channel admission source missing")?
            .record_admission_failure(&self.fabric, cancelled)
            .await;
        self.source = None;
        if let Some(ticket) = self.ticket.take() {
            ticket.finish(result.is_ok());
        }
        result
    }
}
impl Drop for ChannelAdmissionGuard {
    fn drop(&mut self) {
        let Some(source) = self.source.take() else {
            return;
        };
        let Some(ticket) = self.ticket.take() else {
            return;
        };
        let cancelled = self.pending.unwrap_or(true);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            ticket.finish(false);
            return;
        };
        let fabric = self.fabric.clone();
        runtime.spawn(async move {
            ticket.finish(matches!(
                tokio::time::timeout(
                    std::time::Duration::from_secs(15),
                    source.record_admission_failure(&fabric, cancelled)
                )
                .await,
                Ok(Ok(()))
            ));
        });
    }
}

impl ChannelSourceReceipt {
    pub(super) async fn record_guarded(
        ctx: Arc<super::ChannelRuntimeContext>,
        generation: Arc<ConfigGeneration>,
        message: super::traits::ChannelMessage,
        run: String,
        ticket: crate::runtime::turn_cleanup::CleanupTicket,
    ) -> anyhow::Result<(Option<MessageEvent>, Arc<Self>, ChannelAdmissionGuard)> {
        let persist_memory = ctx
            .channels_by_name
            .get(&message.channel)
            .and_then(|channel| channel.as_rich())
            .map(|rich| {
                RichChannel::memory_for_message(rich, Arc::clone(&ctx.memory), &message.reply_target, &message.id)
            })
            .transpose()?
            .unwrap_or_else(|| Arc::clone(&ctx.memory));
        let fabric = crate::memory::MemoryFabric::new(Arc::clone(&persist_memory), generation.effective.workspace_id())
            .with_event_recording(generation.effective.memory.event_recording_config())
            .with_ingress_recovery(&generation.effective, &ticket)
            .await?;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let key = conversation_key(ctx.as_ref(), &message);
            let envelope = bridge_envelope(fabric.workspace_id(), &generation, &message, &key, &run);
            // The named agent bound to a bridge instance, so the scheduled
            // work this turn creates is recorded as that agent's.
            let serving = super::ramflux::serving_agent(
                &generation.effective,
                ctx.memory.agent_registry(),
                &envelope.workspace_id,
                &envelope.resolved_owner_id(),
                &message.channel,
            );
            let input_key = ctx
                .channels_by_name
                .get(&message.channel)
                .and_then(|channel| channel.as_rich())
                .and_then(|rich| rich.inbound_idempotency_key(&message.reply_target, &message.id))
                .unwrap_or_else(|| format!("channel:{}:{}", message.channel, message.id));
            let mut ticket = Some(ticket);
            let mut admission = None;
            let operation = async {
                let event = fabric
                    .record_inbound_user_message_best_effort(
                        envelope.message_scope(),
                        stored_input(&message.content),
                        Some(input_key.clone()),
                        "channel",
                    )
                    .await?;
                if let Some(event) = event.as_ref().filter(|event| event.id > 0) {
                    anyhow::ensure!(
                        event.idempotency_key.as_deref() == Some(input_key.as_str()),
                        "channel input idempotency identity changed"
                    );
                }
                let source = Arc::new(
                    Self::issue(
                        persist_memory.as_ref(),
                        &generation,
                        &message,
                        &key,
                        &run,
                        event.as_ref(),
                        serving.clone(),
                    )
                    .await?,
                );
                admission = Some(ChannelAdmissionGuard {
                    source: Some(Arc::clone(&source)),
                    fabric: fabric.clone(),
                    ticket: Some(ticket.take().context("channel input cleanup ticket missing")?),
                    pending: None,
                });
                let timestamp = super::to_rfc3339_timestamp(message.timestamp);
                // Write the transcript only after its source has a recoverable
                // event identity. Do not append the message event a second time.
                super::append_sender_turn(
                    ctx.as_ref(),
                    &generation,
                    &key,
                    &message.channel,
                    &message.sender,
                    Some(&message.reply_target),
                    crate::agent::turn_contracts::inbound_user_message(&message.content),
                    super::channel_message_visibility(&message),
                    timestamp.as_deref(),
                    Some(&message.id),
                    &run,
                    false,
                    &persist_memory,
                )
                .await;
                if let Some(channel) = ctx.channels_by_name.get(&message.channel) {
                    if let Some(rich) = channel.as_rich() {
                        let stored = format!("convturn:{}:user:{}", key.canonical, message.id);
                        rich.record_erasure(&message.reply_target, &message.id, &stored, &stored);
                        let event_key = input_key.clone();
                        rich.record_erasure(&message.reply_target, &message.id, &event_key, &event_key);
                    }
                }
                Ok::<_, anyhow::Error>((event, source))
            };
            // No deadline: a store that is still working is not a failure.
            let result = operation.await;
            let result = match result {
                Ok((event, source)) => admission
                    .take()
                    .map(|guard| (event, source, guard))
                    .context("channel input owner did not issue a guard"),
                Err(_error) if fabric.ingress_already_accepted() => {
                    if let Some(ticket) = ticket.take() {
                        ticket.finish(true);
                    }
                    Err(crate::runtime::ingress_recovery::AlreadyAccepted.into())
                }
                Err(error) => {
                    if admission.is_none() {
                        let recovery = async {
                            let event = persist_memory
                                .find_owned_message_event_by_idempotency_key(
                                    fabric.workspace_id(),
                                    &envelope.resolved_owner_id(),
                                    &input_key,
                                )
                                .await?
                                .context("channel input commit is unconfirmed")?;
                            anyhow::ensure!(
                                event.idempotency_key.as_deref() == Some(input_key.as_str()),
                                "channel recovery input identity changed"
                            );
                            Self::issue(
                                persist_memory.as_ref(),
                                &generation,
                                &message,
                                &key,
                                &run,
                                Some(&event),
                                serving.clone(),
                            )
                            .await
                        };
                        if let Ok(source) = recovery.await {
                            admission = Some(ChannelAdmissionGuard {
                                source: Some(Arc::new(source)),
                                fabric,
                                ticket: ticket.take(),
                                pending: None,
                            });
                        }
                    }
                    if let Some(mut guard) = admission {
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(15),
                            guard.finish_failure(sender.is_closed()),
                        )
                        .await;
                    } else if let Some(ticket) = ticket {
                        ticket.finish(false);
                    }
                    Err(error)
                }
            };
            let _ = sender.send(result);
        });
        receiver.await.context("channel input owner ended without a receipt")?
    }

    async fn record_admission_failure(
        &self,
        fabric: &crate::memory::MemoryFabric,
        cancelled: bool,
    ) -> anyhow::Result<()> {
        if !self.generation.effective.memory.should_record_user_message_event() {
            return Ok(());
        }
        anyhow::ensure!(
            fabric.workspace_id() == self.envelope.workspace_id,
            "channel cleanup workspace changed"
        );
        let id = self
            .envelope
            .source_message_event_id
            .as_deref()
            .context("channel cleanup source missing")?;
        let run = self.envelope.run_id.as_deref().context("channel cleanup run missing")?;
        let event = fabric
            .memory()
            .find_owned_message_event(fabric.workspace_id(), &self.envelope.resolved_owner_id(), id)
            .await?
            .context("channel cleanup input is not durable")?;
        let mut input_scope = self.envelope.message_scope();
        // The inbound row precedes its own source-id attachment.
        input_scope.causation_event_id = None;
        anyhow::ensure!(
            event.id > 0
                && event.event_id == id
                && event.workspace_id == fabric.workspace_id()
                && event.owner_id == input_scope.owner_id
                && event.source == input_scope.source
                && event.channel == input_scope.channel
                && event.sender == input_scope.sender
                && event.recipient == input_scope.recipient
                && event.session_key == input_scope.session_key
                && event.run_id == input_scope.run_id
                && event.parent_run_id == input_scope.parent_run_id
                && event.parent_session_key == input_scope.parent_session_key
                && event.subject == input_scope.subject
                && event.agent_id == input_scope.agent_id
                && event.persona_id == input_scope.persona_id
                && event.attempt_id == input_scope.attempt_id
                && event.lease_epoch == input_scope.lease_epoch
                && event.goal_id == input_scope.goal_id
                && event.correlation_id == input_scope.correlation_id
                && event.causation_event_id == input_scope.causation_event_id
                && event.config_generation_id == input_scope.config_generation_id
                && event.config_source_revision == input_scope.config_source_revision
                && event.visibility == input_scope.visibility
                && event.role == "user"
                && event.event_type == "message.created"
                && event.content == stored_input(&self.input),
            "channel cleanup input differs from its source"
        );
        let summary = "channel input admission did not complete";
        let payload = serde_json::json!({ "run_id": run, "source_event_id": id,
            "status": if cancelled { "cancelled" } else { "failed" }, "summary": summary });
        let scope = self.envelope.message_scope();
        let result = crate::runtime::ingress_recovery::commit_admission_failure(
            fabric,
            scope.clone(),
            summary,
            serde_json::to_string(&payload)?,
            format!("turn:{run}:admission-failed"),
        )
        .await?;
        anyhow::ensure!(
            result.id > 0
                && !result.event_id.is_empty()
                && result.workspace_id == fabric.workspace_id()
                && result.owner_id == scope.owner_id
                && result.source == scope.source
                && result.channel == scope.channel
                && result.sender == scope.sender
                && result.recipient == scope.recipient
                && result.session_key == scope.session_key
                && result.run_id == scope.run_id
                && result.parent_run_id == scope.parent_run_id
                && result.parent_session_key == scope.parent_session_key
                && result.subject == scope.subject
                && result.goal_id == scope.goal_id
                && result.correlation_id == scope.correlation_id
                && result.agent_id == scope.agent_id
                && result.persona_id == scope.persona_id
                && result.attempt_id == scope.attempt_id
                && result.lease_epoch == scope.lease_epoch
                && result.config_generation_id == scope.config_generation_id
                && result.config_source_revision == scope.config_source_revision
                && result.causation_event_id == scope.causation_event_id
                && result.visibility == scope.visibility
                && result.idempotency_key.as_deref() == Some(format!("turn:{run}:admission-failed").as_str())
                && result.role == "event"
                && result.event_type == "turn.admission.failed"
                && result.content == format!("turn.admission.failed {summary}")
                && result
                    .raw_payload_json
                    .as_deref()
                    .map(serde_json::from_str::<serde_json::Value>)
                    .transpose()?
                    .as_ref()
                    == Some(&payload),
            "channel admission failure retry conflicts with source or status"
        );
        let durable = fabric
            .memory()
            .find_owned_message_event(
                fabric.workspace_id(),
                scope.owner_id.as_deref().context("admission failure owner missing")?,
                &result.event_id,
            )
            .await?
            .context("admission failure receipt is not durable")?;
        anyhow::ensure!(
            serde_json::to_value(durable)? == serde_json::to_value(&result)?,
            "admission failure receipt differs from durable event"
        );
        Ok(())
    }

    pub(super) async fn issue(
        memory: &dyn Memory,
        generation: &Arc<ConfigGeneration>,
        message: &super::traits::ChannelMessage,
        key: &super::ConversationKey,
        run_id: &str,
        recorded: Option<&MessageEvent>,
        serving_agent: Option<String>,
    ) -> anyhow::Result<Self> {
        let mut envelope = Self::source_envelope(generation, message, key, run_id)?.with_serving_agent(serving_agent);
        if let Some(recorded) = recorded.filter(|event| event.id > 0 && !event.event_id.is_empty()) {
            let scope = envelope.message_scope();
            anyhow::ensure!(
                recorded.workspace_id == envelope.workspace_id
                    && recorded.owner_id.as_deref() == Some(envelope.resolved_owner_id().as_str())
                    && recorded.source == scope.source
                    && recorded.channel == scope.channel
                    && recorded.sender == scope.sender
                    && recorded.recipient == scope.recipient
                    && recorded.session_key.as_deref() == Some(envelope.session_key.as_str())
                    && recorded.run_id == envelope.run_id
                    && recorded.parent_run_id == envelope.parent_run_id
                    && recorded.parent_session_key.is_none()
                    && recorded.agent_id == envelope.agent_id
                    && recorded.persona_id == envelope.persona_id
                    && recorded.attempt_id == envelope.attempt_id
                    && recorded.lease_epoch == envelope.lease_epoch
                    && recorded.subject == scope.subject
                    && recorded.role == "user"
                    && recorded.event_type == "message.created"
                    && recorded.config_generation_id == envelope.config_generation_id
                    && recorded.config_source_revision == envelope.config_source_revision
                    && recorded.visibility == envelope.visibility
                    && recorded.content == stored_input(&message.content),
                "channel source event differs from admitted transport input"
            );
            let durable = memory
                .find_owned_message_event(
                    &envelope.workspace_id,
                    &envelope.resolved_owner_id(),
                    &recorded.event_id,
                )
                .await?
                .context("channel source event is not durable")?;
            anyhow::ensure!(
                serde_json::to_value(&durable)? == serde_json::to_value(recorded)?,
                "channel source receipt differs from durable input"
            );
            envelope = envelope.with_source_message_event_id(recorded.event_id.clone());
        }
        Ok(Self {
            message_id: message.id.clone(),
            current_input_key: super::inbound_policy::conversation_memory_key(message),
            envelope,
            input: Arc::from(message.content.as_str()),
            generation: Arc::clone(generation),
            chat_type: super::chat_kind_from_message(message).scope_chat_type().to_owned(),
        })
    }

    fn source_envelope(
        generation: &Arc<ConfigGeneration>,
        message: &super::traits::ChannelMessage,
        key: &super::ConversationKey,
        run_id: &str,
    ) -> anyhow::Result<RuntimeEnvelope> {
        anyhow::ensure!(
            !message.channel.is_empty() && !message.sender.is_empty() && !run_id.is_empty(),
            "channel source has incomplete transport identity"
        );
        let workspace_id = generation.effective.workspace_id();
        Ok(bridge_envelope(&workspace_id, generation, message, key, run_id))
    }

    pub(super) const fn envelope(&self) -> &RuntimeEnvelope {
        &self.envelope
    }

    /// Resolve the immutable model identity before constructing its transport.
    ///
    /// A turn on the bridge instance of a named agent with its own provider
    /// and model binds that agent's provider, model and credential from the
    /// pinned generation; every other turn binds the route as before.
    pub(super) fn bind_model(&self, provider: &str, model: &str) -> anyhow::Result<ChannelTurnProof> {
        let agent = super::ramflux::bound_agent(
            &self.generation.effective,
            self.envelope.channel.as_deref().unwrap_or_default(),
        )
        .filter(|(_, agent)| !agent.provider.trim().is_empty() && !agent.model.trim().is_empty())
        .map(|(name, _)| name);
        let choice = crate::agent::entry::resolve_agent_model_choice(
            &self.generation.effective,
            Some(provider),
            Some(model),
            agent,
        )?;
        let selected_credential = agent.map(|_| choice.binding().credential_reference().clone());
        Ok(ChannelTurnProof {
            envelope: self.envelope.clone(),
            owner: self.envelope.resolved_owner_id(),
            scope: self.envelope.memory_write_context(&self.chat_type),
            input: Arc::clone(&self.input),
            generation: Arc::clone(&self.generation),
            choice,
            selected_credential,
        })
    }
}

/// This proof authenticates input and selection; provider construction must use
/// the same selection before it can execute an admitted decision.
pub(crate) struct ChannelTurnProof {
    envelope: RuntimeEnvelope,
    owner: String,
    scope: crate::memory::principal::MemoryWriteContext,
    input: Arc<str>,
    generation: Arc<ConfigGeneration>,
    choice: crate::agent::entry::AgentModelChoice,
    /// The bound agent's credential reference; `None` derives it from the
    /// configuration for the route's provider.
    selected_credential: Option<crate::providers::credentials::CredentialRef>,
}

impl crate::runtime::turn_source::TurnSourceProof for ChannelTurnProof {
    fn owner_isolated(&self) -> bool {
        self.envelope.owner_isolated
    }
    fn source_memory_principal(&self) -> crate::memory::MemoryPrincipal {
        self.envelope.memory_principal()
    }

    fn workspace_id(&self) -> &str {
        &self.envelope.workspace_id
    }
    fn owner_id(&self) -> &str {
        &self.owner
    }
    fn session_key(&self) -> &str {
        &self.envelope.session_key
    }
    fn run_id(&self) -> &str {
        self.envelope.run_id.as_deref().unwrap_or_default()
    }
    fn task_id(&self) -> Option<&str> {
        self.envelope.task_id.as_deref()
    }
    fn routing_input(&self) -> &str {
        &self.input
    }
    fn provider_name(&self) -> &str {
        self.choice.provider_name()
    }
    fn model_name(&self) -> &str {
        self.choice.model_name()
    }
    fn selected_credential(&self) -> Option<&crate::providers::credentials::CredentialRef> {
        self.selected_credential.as_ref()
    }
    fn config_source_revision(&self) -> &str {
        &self.generation.source_revision.fingerprint_sha256
    }
    fn source_event_id(&self) -> Option<&str> {
        self.envelope.source_message_event_id.as_deref()
    }
    fn memory_scope(&self) -> &crate::memory::principal::MemoryWriteContext {
        &self.scope
    }
    fn model_binding(&self) -> &crate::agent::entry::AgentModelBinding {
        self.choice.binding()
    }
    fn config_generation_id(&self) -> u64 {
        self.generation.id.0
    }
    fn surface(&self) -> crate::tools::capability::turn_state::TurnSurfaceKind {
        crate::tools::capability::turn_state::TurnSurfaceKind::Channel
    }
    fn policy_channel(&self) -> &str {
        self.envelope.channel.as_deref().unwrap_or_default()
    }
    fn policy_sender(&self) -> &str {
        self.envelope.sender.as_deref().unwrap_or_default()
    }
    fn policy_chat_type(&self) -> &str {
        self.scope.chat_type.as_deref().unwrap_or("private")
    }
}

/// Assemble a recorded channel source for shared-loop fixtures without exposing
/// constructors for ChannelTurnProof or inventing a durable event identity.
#[cfg(test)]
pub(crate) async fn recorded_fixture_source(
    generation: &Arc<ConfigGeneration>,
    memory: Arc<dyn Memory>,
    message: &super::traits::ChannelMessage,
    run_id: &str,
    selection: (&str, &str),
) -> anyhow::Result<(ChannelTurnProof, RuntimeEnvelope)> {
    let key = conversation_key_with_epoch(message, 0);
    let envelope = ChannelSourceReceipt::source_envelope(generation, message, &key, run_id)?;
    let fabric = crate::memory::MemoryFabric::new(Arc::clone(&memory), generation.effective.workspace_id())
        .with_event_recording(generation.effective.memory.event_recording_config());
    let event = fabric
        .record_inbound_user_message(envelope.message_scope(), &message.content, None, None)
        .await?;
    let source =
        ChannelSourceReceipt::issue(memory.as_ref(), generation, message, &key, run_id, Some(&event), None).await?;
    Ok((source.bind_model(selection.0, selection.1)?, source.envelope().clone()))
}

#[cfg(test)]
mod group_key_tests {
    use super::*;

    #[test]
    fn group_session_key_is_injective_across_epochs_and_delimiters() {
        // Clean IDs retain the exact documented format.
        assert_eq!(
            group_session_key("ramflux", "conv-grp-1", 0),
            "channel:ramflux:#group:conv-grp-1"
        );
        assert_eq!(
            group_session_key("ramflux", "conv-grp-1", 1),
            "channel:ramflux:#group:conv-grp-1:e1"
        );
        assert_eq!(
            group_owner_id("ws-1", "ramflux", "conv-grp-1"),
            "owner:ws-1:ramflux:#group:conv-grp-1"
        );

        // Even if called directly with ':' in conversation_id, epoch 0 vs epoch 1 never collide.
        let crafted_epoch0 = group_session_key("ramflux", "room1:e1", 0);
        let plain_epoch1 = group_session_key("ramflux", "room1", 1);
        assert_ne!(crafted_epoch0, plain_epoch1);
        assert_eq!(crafted_epoch0, "channel:ramflux:#group:room1%3Ae1");
        assert_eq!(plain_epoch1, "channel:ramflux:#group:room1:e1");

        // Percent-encoding is injective on literal '%' sequences as well.
        assert_ne!(
            group_session_key("ramflux", "room1%3Ae1", 0),
            group_session_key("ramflux", "room1:e1", 0)
        );
    }
}
