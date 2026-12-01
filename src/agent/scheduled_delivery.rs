//! Delivery of a successful scheduled agent reply into the session that
//! created its job (`deliver = message`).
//!
//! The reply goes out as a mailbox message from the scheduled session to the
//! creating message's session, which wakes a turn there. Every case without a
//! resolvable creating session, and every failed send, reports a non-delivery,
//! and the caller keeps the result as a note.
use crate::agent::diagnostics::error_class;
use crate::agent::scheduled_source::ScheduledResultMeta;
use crate::config::Config;
use crate::memory::{Memory, MessageEventScope, MessageEventSource};
use crate::messaging::runtime::MessagingRuntime;
use crate::runtime::envelope::RuntimeEnvelope;
use sha2::{Digest as _, Sha256};
use std::sync::Arc;
use uuid::Uuid;

/// Characters of the reply carried by the message, after redaction.
const MESSAGE_CHARS: usize = 16_000;

/// The bridge conversation each cron run's `message` delivery started an
/// unsolicited turn in, keyed by the run id (`cron:{job}:{attempt}`). The
/// scheduler takes the entry after the run's commit, so an `announce` to the
/// same conversation is not sent a second time. Only cron runs are recorded,
/// and every claimed cron run takes its entry, so the map holds in-flight runs.
static CRON_BRIDGE_DELIVERIES: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, BridgeTarget>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

/// A bridge instance name (`ramflux:<id_hash(account)>`) and a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BridgeTarget {
    pub channel: String,
    pub conversation_id: String,
}

/// The bridge conversation the `message` delivery of cron run `run_id`
/// reached, if it reached one. Removes the record.
pub(crate) fn take_cron_bridge_delivery(run_id: &str) -> Option<BridgeTarget> {
    CRON_BRIDGE_DELIVERIES.lock().remove(run_id)
}

/// The outcome of one delivery attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivered {
    /// The message was accepted into the creating session.
    Sent,
    /// No creating session can be resolved for this run.
    NoTarget,
    /// The send was refused or the messaging backend is unavailable.
    Failed,
}

impl Delivered {
    pub(crate) const fn is_sent(self) -> bool {
        matches!(self, Self::Sent)
    }
}

/// Sends the reply of a successful scheduled run into the session that created
/// its job. Only the outcome class is logged, never the reply or the ids.
pub(crate) async fn deliver_message(
    memory: &Arc<dyn Memory>,
    config: &Config,
    envelope: &RuntimeEnvelope,
    meta: &ScheduledResultMeta,
    reply: &str,
) -> Delivered {
    deliver_reply(memory, config, envelope, meta, None, reply).await
}

/// [`deliver_message`] for work that recorded the session that created it
/// (`origin_session`, a Xin goal's `origin_session_key`): owner-less work of
/// the local operator created in a terminal chat is then delivered into that
/// terminal session.
pub(crate) async fn deliver_reply(
    memory: &Arc<dyn Memory>,
    config: &Config,
    envelope: &RuntimeEnvelope,
    meta: &ScheduledResultMeta,
    origin_session: Option<&str>,
    reply: &str,
) -> Delivered {
    let text = message_text(meta, envelope, reply);
    deliver_text(memory, config, envelope, meta, origin_session, text).await
}

/// Sends `text` as one mailbox message from the run's session into the
/// session that created its job, with a message id derived from the job and
/// the envelope's run, so a repeated delivery of the same run sends once.
///
/// Owned work is delivered to the session of its creating message event.
/// Owner-less work has no owner to look that event up under: it is delivered
/// only when the local operator created it in a terminal chat session, named
/// by `origin_session`, under the terminal owner. Every other case reports a
/// non-delivery. Only the outcome class is logged, never the text or the ids.
pub(crate) async fn deliver_text(
    memory: &Arc<dyn Memory>,
    config: &Config,
    envelope: &RuntimeEnvelope,
    meta: &ScheduledResultMeta,
    origin_session: Option<&str>,
    text: String,
) -> Delivered {
    let mut route = Route::default();
    let outcome = attempt_text(memory, config, envelope, meta, origin_session, text, &mut route).await;
    let (label, reason) = match outcome {
        Delivered::Sent => ("delivered", route.reason.unwrap_or("accepted")),
        Delivered::NoTarget => ("skipped", route.reason.unwrap_or("no_target")),
        Delivered::Failed => ("failed", route.reason.unwrap_or("send_refused")),
    };
    crate::cron::delivery_log::DeliveryLog {
        job_id: &meta.task_id,
        deliver: meta.deliver.as_str(),
        route: route.kind,
        target: route.target.as_deref(),
        bridge: route.bridge_note,
        outcome: label,
        reason,
    }
    .emit();
    outcome
}

/// Where one delivery went, for its log line. Holds no text.
#[derive(Default)]
struct Route {
    /// `bridge`, `mailbox` or `none`.
    kind: &'static str,
    /// The channel kind and a conversation or session key, hashed in the log.
    target: Option<String>,
    /// Why the bridge was not used when the job was created over it.
    bridge_note: Option<&'static str>,
    reason: Option<&'static str>,
}

async fn attempt_text(
    memory: &Arc<dyn Memory>,
    config: &Config,
    envelope: &RuntimeEnvelope,
    meta: &ScheduledResultMeta,
    origin_session: Option<&str>,
    text: String,
    route: &mut Route,
) -> Delivered {
    route.kind = "none";
    let Some(run_id) = envelope.run_id.as_deref() else {
        route.reason = Some("no_run_id");
        return Delivered::NoTarget;
    };
    let (owner, session, agent) = if meta.has_owner {
        match creating_session(memory, config, envelope, meta).await {
            Some(target) => {
                // Work created in a Ramflux bridge conversation answers there
                // as an unsolicited agent turn when the host takes one;
                // otherwise the message goes to the creating session as before.
                if let Some(bridge) = &target.bridge {
                    let started = crate::channels::ramflux::start_unsolicited_turn(
                        &config.workspace_dir,
                        &bridge.channel,
                        &bridge.conversation_id,
                        &text,
                        Some(bridge.reply_scope.clone()),
                    );
                    route.target = Some(format!("{}:{}", bridge.channel, bridge.conversation_id));
                    if started.is_started() {
                        route.kind = "bridge";
                        route.reason = Some("unsolicited_turn_started");
                        if run_id.starts_with("cron:") {
                            CRON_BRIDGE_DELIVERIES.lock().insert(
                                run_id.to_owned(),
                                BridgeTarget {
                                    channel: bridge.channel.clone(),
                                    conversation_id: bridge.conversation_id.clone(),
                                },
                            );
                        }
                        return Delivered::Sent;
                    }
                    route.bridge_note = Some(started.reason());
                }
                route.kind = "mailbox";
                if route.target.is_none() {
                    route.target = Some(format!("session:{}", target.session));
                }
                (target.owner, target.session, target.agent)
            }
            None => {
                route.reason = Some("no_creating_session");
                return Delivered::NoTarget;
            }
        }
    } else {
        let terminal_prefix = RuntimeEnvelope::chat_canonical_session_key("");
        match origin_session.filter(|session| meta.local_operator && session.starts_with(&terminal_prefix)) {
            Some(session) => (
                RuntimeEnvelope::terminal_owner_id(&envelope.workspace_id),
                session.to_owned(),
                "main".to_owned(),
            ),
            None => {
                route.reason = Some("owner_less_no_terminal_origin");
                return Delivered::NoTarget;
            }
        }
    };
    if route.kind == "none" {
        route.kind = "mailbox";
        route.target = Some(format!("session:{session}"));
    }
    let runtime = match MessagingRuntime::for_config(config) {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::warn!(error = %error_class(&error), "Scheduled result messaging unavailable");
            route.reason = Some("messaging_unavailable");
            return Delivered::Failed;
        }
    };
    let source = runtime.address(
        &owner,
        &envelope.session_key,
        envelope.agent_id.as_deref().unwrap_or("main"),
    );
    let target = runtime.address(&owner, &session, &agent);
    // The message continues the creating turn's mailbox chain under the same
    // owner, so a turn woken by a delivered result keeps its wake depth. A
    // creating turn not woken by a mailbox message has no chain and starts one.
    let sender = match runtime.bind(source, meta.source_event_id.as_deref()) {
        Ok(sender) => sender,
        Err(error) => {
            tracing::warn!(error = %error_class(&error), "Scheduled result sender refused");
            route.reason = Some("sender_refused");
            return Delivered::Failed;
        }
    };
    match sender
        .send_with_id(
            target,
            text,
            "text/plain".to_owned(),
            delivery_id(&meta.task_id, run_id),
        )
        .await
    {
        Ok(_) => {
            route.reason = Some("mailbox_accepted");
            Delivered::Sent
        }
        Err(error) => {
            crate::cron::delivery_log::warn_message_refused(&meta.task_id, &error_class(&error).to_string());
            route.reason = Some("message_refused");
            Delivered::Failed
        }
    }
}

/// The session that created owned work.
struct CreatingSession {
    owner: String,
    session: String,
    agent: String,
    /// The Ramflux bridge conversation of the creating message, when it came
    /// in over the bridge.
    bridge: Option<BridgeConversation>,
}

/// A bridge instance (`ramflux:<id_hash(account)>`) and its conversation.
struct BridgeConversation {
    channel: String,
    conversation_id: String,
    /// The creating message's session, owner and agent: the unsolicited
    /// reply is recorded there as that session's assistant message.
    reply_scope: MessageEventScope,
}

/// The owner, session and agent of the message event that created owned
/// work, or `None` when it cannot be resolved or is a session nobody reads.
async fn creating_session(
    memory: &Arc<dyn Memory>,
    config: &Config,
    envelope: &RuntimeEnvelope,
    meta: &ScheduledResultMeta,
) -> Option<CreatingSession> {
    let source_event_id = meta.source_event_id.as_deref()?;
    let owner = envelope.resolved_owner_id();
    let event = match memory
        .find_owned_message_event(&envelope.workspace_id, &owner, source_event_id)
        .await
    {
        Ok(Some(event)) => event,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(error = %error_class(&error), "Scheduled result creator lookup failed");
            return None;
        }
    };
    let session = event.session_key.as_deref()?;
    // A job created by a scheduled run, a heartbeat or inside a child session
    // carries that run's own inbound event. Its session is one nobody reads, so
    // the result keeps its note for the task owner instead of a message into
    // it. A delegate that copies its caller's creating event id leaves the
    // caller's event here, whose source is the caller's, so delivery stays.
    if is_non_interactive_creator(session, &event.source) {
        return None;
    }
    let bridge_event = event
        .channel
        .as_deref()
        .is_some_and(crate::channels::ramflux::is_bridge_channel);
    let agent = receiving_agent(config, envelope, meta, event.agent_id.as_deref(), bridge_event);
    let bridge = event
        .channel
        .as_deref()
        .filter(|channel| crate::channels::ramflux::is_bridge_channel(channel))
        .zip(event.recipient.as_deref().filter(|recipient| !recipient.is_empty()))
        .map(|(channel, conversation_id)| {
            let mut reply_scope = MessageEventScope::new(event.source.clone(), event.visibility.clone())
                .with_owner_id(owner.clone())
                .with_session_key(session)
                .with_channel(channel)
                .with_recipient(conversation_id);
            if let Some(agent_id) = event.agent_id.as_deref() {
                reply_scope = reply_scope.with_agent_id(agent_id);
            }
            if let Some(persona_id) = event.persona_id.as_deref() {
                reply_scope = reply_scope.with_persona_id(persona_id);
            }
            BridgeConversation {
                channel: channel.to_owned(),
                conversation_id: conversation_id.to_owned(),
                reply_scope,
            }
        });
    Some(CreatingSession {
        owner,
        session: session.to_owned(),
        agent,
        bridge,
    })
}

/// The agent whose inbox receives the result in the creating session: the
/// agent that owns that session's partition, which the mailbox checks the
/// receiver against.
///
/// A turn targeted at a named agent runs in that agent's partition and leaves
/// the event's `agent_id` unset; the work it created records the agent as its
/// creator (`n:<name>:<incarnation>`). A child or delegate turn inherits its
/// parent's partition, so a named creator also names the partition of a
/// caller event a delegate copied. A Ramflux bridge turn keeps the Main
/// partition while its work records the serving agent, so a bridge event keeps
/// its own `agent_id`, else `main`.
fn receiving_agent(
    config: &Config,
    envelope: &RuntimeEnvelope,
    meta: &ScheduledResultMeta,
    event_agent: Option<&str>,
    bridge_event: bool,
) -> String {
    let event_agent = || event_agent.unwrap_or("main").to_owned();
    if bridge_event {
        return event_agent();
    }
    let creator = match envelope.source {
        crate::runtime::envelope::RuntimeSource::Cron => {
            crate::cron::job_creator(config, &meta.task_id).map(|(_, stamp)| stamp)
        }
        crate::runtime::envelope::RuntimeSource::Xin => {
            crate::xin::store::task_creator(config, &meta.task_id).map(|(_, stamp)| stamp)
        }
        _ => return event_agent(),
    };
    match creator {
        Ok(stamp) => crate::cron::agent_jobs::creator_name(&stamp).map_or_else(event_agent, str::to_owned),
        Err(error) => {
            crate::cron::delivery_log::warn_creator_unreadable(&meta.task_id, &error_class(&error).to_string());
            event_agent()
        }
    }
}

/// Whether the creating event belongs to a scheduled run, a heartbeat or a
/// child session (spawned session, session worker or delegate).
fn is_non_interactive_creator(session: &str, source: &MessageEventSource) -> bool {
    session.starts_with("cron:")
        || session.starts_with("xin:")
        || session.starts_with("spawn:")
        || matches!(
            source,
            MessageEventSource::Cron
                | MessageEventSource::Xin
                | MessageEventSource::Heartbeat
                | MessageEventSource::SessionsSpawn
                | MessageEventSource::SessionWorker
                | MessageEventSource::Delegate
        )
}

/// The message body: a header naming the job and its finish time, the bounded
/// reply, and the transcript session the run wrote. The finish time is the
/// run's own value, so the body of one run is byte-identical on every send.
fn message_text(meta: &ScheduledResultMeta, envelope: &RuntimeEnvelope, reply: &str) -> String {
    let label = meta.name.as_deref().unwrap_or(meta.task_id.as_str());
    format!(
        "[Scheduled result] {label} finished at {}:\n\n{}\n\n(transcript {})",
        meta.finished_at,
        bounded_reply(reply),
        envelope.session_key,
    )
}

/// The reply after the persisted-text redaction, cut at `MESSAGE_CHARS`.
fn bounded_reply(reply: &str) -> String {
    let redacted = crate::agent::terminal::redact_persisted_text(reply);
    if redacted.chars().count() <= MESSAGE_CHARS {
        return redacted;
    }
    let mut cut: String = redacted.chars().take(MESSAGE_CHARS).collect();
    cut.push_str(" [truncated]");
    cut
}

/// A message id derived from the job and the run, so a run recorded twice
/// (a retry of the record path) sends one message. The id is a version 8
/// (custom) UUID over the first 16 bytes of a SHA-256 digest.
fn delivery_id(task_id: &str, run_id: &str) -> Uuid {
    // Both parts are length-prefixed, so no pair of ids hashes like another.
    let input = format!(
        "prx-scheduled-result:{}:{task_id}:{}:{run_id}",
        task_id.len(),
        run_id.len()
    );
    let digest = Sha256::digest(input.as_bytes());
    let mut bytes = [0_u8; 16];
    for (slot, byte) in bytes.iter_mut().zip(digest.iter()) {
        *slot = *byte;
    }
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}
