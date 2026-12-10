//! The main chat consumes mailbox data as model input, never as an operator command.
use crate::channels::traits::ChannelMessage;
use crate::messaging::runtime::{MessageInput, MessagingRuntime, SessionInbox};
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
#[error("terminal_session_erased: cached history discarded; starting a new chat")]
pub struct SessionErased;

pub(super) async fn pin_epoch(config: &crate::config::Config, session: &str) -> anyhow::Result<()> {
    if config.memory.backend != "sqlite" {
        return Ok(());
    }
    let config = config.clone();
    let session = session.to_owned();
    crate::runtime::blocking::spawn_blocking(move || {
        let runtime = MessagingRuntime::for_config(&config)?;
        let owner = super::chat_runtime_envelope(&runtime.workspace, &session).resolved_owner_id();
        runtime.store.pin_terminal_epoch(&runtime.workspace, &owner, &session)
    })
    .await?
}

pub(super) struct ChatInbox {
    pub(super) runtime: Arc<MessagingRuntime>,
    inbox: SessionInbox,
    session: String,
    wake: bool,
    pending: std::collections::HashMap<String, MessageInput>,
}
impl ChatInbox {
    pub(super) fn open(config: &crate::config::Config, session: &str) -> anyhow::Result<Option<Self>> {
        if config.memory.backend != "sqlite" {
            return Ok(None);
        }
        let runtime = MessagingRuntime::for_config(config)?;
        let owner = super::chat_runtime_envelope(&config.workspace_id(), session).resolved_owner_id();
        let inbox = runtime.register(runtime.address(&owner, session, "main"))?;
        Ok(Some(Self {
            runtime,
            inbox,
            session: session.into(),
            wake: true,
            pending: Default::default(),
        }))
    }
    /// Other local processes (a sibling `prx chat`, Console, or the daemon)
    /// write directly to the SQLite mailbox. Check for unread SQLite rows first
    /// so cross-controller messages wake this chat within one tick even when no
    /// `prx daemon` is running; otherwise fall back to the live daemon probe.
    pub(super) async fn wake_from_daemon(&mut self, config: &crate::config::Config) {
        if self.inbox.has_unread() {
            self.wake();
            return;
        }
        let Ok(path) = crate::runtime::host_bootstrap::runtime_path(config) else {
            return;
        };
        let port = crate::runtime::blocking::spawn_blocking(move || {
            use std::io::Read as _;
            const MAX_RUNTIME_BYTES: u64 = 4096;
            let mut bytes = Vec::new();
            std::fs::File::open(path)
                .ok()?
                .take(MAX_RUNTIME_BYTES + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            if bytes.len() > MAX_RUNTIME_BYTES as usize {
                return None;
            }
            let record: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
            let url = reqwest::Url::parse(record.get("api_base")?.as_str()?).ok()?;
            if url.scheme() != "http" || url.host_str() != Some("127.0.0.1") {
                return None;
            }
            url.port()
        })
        .await
        .ok()
        .flatten();
        if let Some(port) = port
            && matches!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(200),
                    tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
                )
                .await,
                Ok(Ok(_))
            )
        {
            self.wake();
        }
    }

    pub(super) const fn wake(&mut self) {
        self.wake = true;
    }
    pub(super) async fn notified(&mut self) {
        self.inbox.notified().await;
    }
    pub(super) fn poll(&mut self) -> anyhow::Result<Vec<MessageInput>> {
        let woken = std::mem::take(&mut self.wake);
        let notified = self.inbox.take_notification();
        if !woken && !notified {
            return Ok(Vec::new());
        }
        let inputs = self.inbox.poll()?;
        for input in &inputs {
            if input.auto_start()
                && let Some(event) = input.receipt.adopted_message_event_id
            {
                self.pending.insert(event.to_string(), input.clone());
            }
        }
        if !inputs.is_empty() && self.inbox.has_unread() {
            self.wake = true;
        }
        Ok(inputs)
    }
    pub(super) fn fenced(&self) -> bool {
        !self.inbox.live()
    }
    pub(super) fn drain(&mut self) {
        self.pending.clear();
    }
    pub(super) fn take_input(&mut self, message: &ChannelMessage) -> anyhow::Result<Option<MessageInput>> {
        let Some(event) = cause(message) else {
            return Ok(None);
        };
        let input = self
            .pending
            .remove(event)
            .ok_or_else(|| anyhow::anyhow!("mailbox input is no longer queued"))?;
        input.verify(&self.runtime)?;
        anyhow::ensure!(input.text == message.content, "mailbox input content differs");
        Ok(Some(input))
    }
    pub(super) fn session(&self) -> &str {
        &self.session
    }
}

pub(super) fn channel_input(input: &MessageInput) -> anyhow::Result<ChannelMessage> {
    let event = input
        .receipt
        .adopted_message_event_id
        .ok_or_else(|| anyhow::anyhow!("adopted message event missing"))?;
    Ok(ChannelMessage {
        id: format!("mailbox:{event}"),
        sender: "session-message".into(),
        sender_is_bot: true,
        content: input.text.clone(),
        channel: "terminal".into(),
        reply_target: input.message.to.session.clone(),
        timestamp: u64::try_from(chrono::Utc::now().timestamp())?,
        ..ChannelMessage::default()
    })
}

pub(super) fn cause(message: &ChannelMessage) -> Option<&str> {
    (message.sender == "session-message" && message.sender_is_bot)
        .then(|| message.id.strip_prefix("mailbox:"))
        .flatten()
}

pub(super) async fn send_command(
    config: &crate::config::Config,
    memory: &Arc<dyn crate::memory::Memory>,
    parent: &str,
    focused: Option<&str>,
    message: &ChannelMessage,
    sessions: &mut super::sessions::ChatSessionsHandle,
) -> anyhow::Result<String> {
    use crate::messaging::send::MailboxSender;
    anyhow::ensure!(
        super::is_local_operator_input(message) && !message.sender_is_bot,
        "/msg requires local operator input"
    );
    let runtime = MessagingRuntime::for_config(config)?;
    let owner = super::chat_runtime_envelope(&config.workspace_id(), parent).resolved_owner_id();
    let source_session = if let Some(focused) = focused {
        sessions
            .child_run(focused)
            .await
            .map(|run| run.session_scope_key)
            .unwrap_or_else(|| parent.into())
    } else {
        parent.into()
    };
    let mut source = runtime.address(&owner, &source_session, "main");
    if let Some(agent) = runtime
        .store
        .logical_agent(&runtime.workspace, &owner, &source_session)?
    {
        source.agent = agent;
    }
    let level = if source_session == parent {
        config.autonomy.level
    } else {
        let store = memory
            .child_session_store()
            .ok_or_else(|| anyhow::anyhow!("child store unavailable"))?;
        let record = store
            .sessions(&runtime.workspace, &owner)?
            .into_iter()
            .find(|record| record.session_key == source_session && record.parent_session == parent)
            .ok_or_else(|| anyhow::anyhow!("child_session_unknown"))?;
        crate::security::agent_level::live_wins_to_full(
            record.level,
            crate::security::agent_level::named_child_level(config, Some(&record.agent), config.autonomy.level)
                .unwrap_or(config.autonomy.level),
        )
    };
    let policy = crate::security::SecurityPolicy {
        autonomy: level,
        ..crate::security::SecurityPolicy::from_config(&config.autonomy, &config.workspace_dir)
            .with_workspace_id(config.workspace_id().into_owned())
    };
    crate::security::SideEffectGate::new(&policy)
        .authorize_resource_operation(
            "sessions_send",
            "sessions_send:message",
            crate::security::policy::ResourceRiskLevel::Low,
            None,
        )
        .map_err(anyhow::Error::msg)?;
    let (target, text) = super::commands::msg::parse(&message.content, &source)?;
    let shown_target = target.session.clone();
    let session = resolve_target_session(
        &target.session,
        parent,
        sessions,
        memory.as_ref(),
        &runtime.workspace,
        &owner,
    )
    .await?;
    let target = runtime.alias(&source, &serde_json::Value::String(session))?;
    let sender = runtime.bind(source, None)?;
    Ok(format_msg_result(
        &shown_target,
        sender.send(target, text, "text/plain".into()).await,
    ))
}

/// One human line for a `/msg` result: `Sent to <target> · queued · id
/// <short id>`, or `Not sent: <reason>`.
fn format_msg_result(
    target: &str,
    result: crate::messaging::mailbox::MailboxResult<crate::messaging::mailbox::MailboxPublished>,
) -> String {
    use crate::messaging::mailbox::MailboxSendState;
    match result {
        Ok(sent) if sent.state == MailboxSendState::Failed => {
            format!(
                "Not sent: {}",
                sent.error.as_deref().unwrap_or("the mailbox refused the message")
            )
        }
        Ok(sent) => {
            let state = if sent.state == MailboxSendState::Acked {
                "accepted"
            } else {
                "queued"
            };
            let id = sent.message_id.to_string();
            let short_id = id.get(..8).unwrap_or(&id);
            format!("Sent to {target} \u{00B7} {state} \u{00B7} id {short_id}")
        }
        Err(crate::messaging::mailbox::MailboxError::Unauthorized) => format!(
            "Not sent: {target} is not a session you can message (use #N, a child run id, or a session id from /sessions)"
        ),
        Err(error) => format!("Not sent: {error}"),
    }
}

/// Map the operator's `/msg` target to a session key, accepting what
/// `sessions_send` accepts for a local target: a display sequence (`#N` or
/// `N`), a child run id or session key of this chat, a child run id or
/// `spawn:` key of any chat of the same owner (from the child-session store),
/// and otherwise the text itself (another session key, `main`, `parent`),
/// which the mailbox resolves.
async fn resolve_target_session(
    token: &str,
    caller_session: &str,
    sessions: &mut super::sessions::ChatSessionsHandle,
    memory: &dyn crate::memory::Memory,
    workspace: &str,
    owner: &str,
) -> anyhow::Result<String> {
    if let Some(seq) = super::sessions::command::parse_seq_arg(token) {
        let run = sessions.resolve_run_id(seq).await?;
        let run = sessions
            .child_run(&run)
            .await
            .ok_or_else(|| anyhow::anyhow!("message target #{seq} is not a child session"))?;
        return Ok(run.session_scope_key);
    }
    // A child's run id names its session, as it does for `sessions_send`,
    // whether the child is running or finished.
    if let Some(run) = sessions.child_run(token).await {
        return Ok(run.session_scope_key);
    }
    if let Some(store) = memory.child_session_store() {
        let spawn_key = format!("spawn:{token}");
        if let Some(record) = store.sessions(workspace, owner)?.into_iter().find(|record| {
            record.session_key == token || record.session_key == spawn_key || record.runs.iter().any(|run| run == token)
        }) {
            return Ok(record.session_key);
        }
    }
    // The short id of a chat session of the same owner (`chat-…`, as
    // `/sessions` and the banner print it) names the session whose key ends
    // in it under the caller's own key prefix.
    if token.starts_with("chat-")
        && !token.contains(':')
        && let Some((prefix, _)) = caller_session.rsplit_once(':')
    {
        return Ok(format!("{prefix}:{token}"));
    }
    Ok(token.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::execution::ToolExecutionContext;
    use crate::tools::sessions_spawn::MailboxAnnouncement;

    fn sqlite_config(dir: &std::path::Path) -> crate::config::Config {
        let mut config = crate::config::Config::default();
        config.workspace_dir = dir.to_path_buf();
        config.config_path = dir.join("config.toml");
        config.memory.backend = "sqlite".to_owned();
        config
    }

    #[tokio::test]
    async fn chat_mailbox_announcement_wakes_chat_inbox_with_auto_start() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let config = sqlite_config(dir.path());
        let chat_session_key = crate::runtime::envelope::RuntimeEnvelope::chat_canonical_session_key("chat-wake-1");
        let mut inbox = ChatInbox::open(&config, &chat_session_key)?.expect("sqlite backend must open ChatInbox");
        // Drain initial open wake so only the incoming announcement triggers wakeup.
        assert!(inbox.poll()?.is_empty());

        let workspace_id = config.workspace_id().into_owned();
        let envelope = crate::chat::chat_runtime_envelope(&workspace_id, &chat_session_key);
        let context = ToolExecutionContext::new(envelope, "private").with_chat_id("terminal:user");
        let announcement = MailboxAnnouncement::capture_from_context(
            &context,
            &config,
            Some("terminal:user"),
            "spawn:run-chat-1",
            None,
        )
        .expect("RuntimeSource::Chat must capture MailboxAnnouncement");

        let delivered = announcement
            .deliver("run-chat-1", true, "child finished cleanly", &[])
            .await;
        assert!(delivered, "MailboxAnnouncement::deliver must succeed for prx chat");

        // The live inbox notification must wake promptly without waiting for a timer tick.
        tokio::time::timeout(std::time::Duration::from_secs(2), inbox.notified())
            .await
            .expect("ChatInbox::notified must resolve immediately after mailbox delivery");
        inbox.wake();

        let inputs = inbox.poll()?;
        assert_eq!(inputs.len(), 1, "expected one adopted mailbox input");
        let input = inputs.first().expect("checked len == 1");
        assert!(
            input.auto_start(),
            "subagent completion announcement must auto-start parent turn"
        );
        assert!(
            input.text.contains("child finished cleanly"),
            "expected child result in mailbox input, got: {}",
            input.text
        );
        let channel_msg = channel_input(input)?;
        let taken = inbox.take_input(&channel_msg)?;
        assert!(
            taken.is_some(),
            "ChatInbox::take_input must verify and yield the queued announcement"
        );
        Ok(())
    }

    #[tokio::test]
    async fn chat_inbox_rearms_wake_when_multiple_announcements_queue() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let config = sqlite_config(dir.path());
        let chat_session_key = crate::runtime::envelope::RuntimeEnvelope::chat_canonical_session_key("chat-wake-2");
        let mut inbox = ChatInbox::open(&config, &chat_session_key)?.expect("sqlite backend must open ChatInbox");
        assert!(inbox.poll()?.is_empty());

        let workspace_id = config.workspace_id().into_owned();
        let envelope = crate::chat::chat_runtime_envelope(&workspace_id, &chat_session_key);
        let context = ToolExecutionContext::new(envelope, "private").with_chat_id("terminal:user");

        let first = MailboxAnnouncement::capture_from_context(
            &context,
            &config,
            Some("terminal:user"),
            "spawn:run-multi-1",
            None,
        )
        .expect("capture first");
        let second = MailboxAnnouncement::capture_from_context(
            &context,
            &config,
            Some("terminal:user"),
            "spawn:run-multi-2",
            None,
        )
        .expect("capture second");

        assert!(first.deliver("run-multi-1", true, "first result", &[]).await);
        assert!(second.deliver("run-multi-2", true, "second result", &[]).await);

        let batch1 = inbox.poll()?;
        assert_eq!(batch1.len(), 1);
        let first_item = batch1.first().expect("test: first batch item");
        assert!(first_item.auto_start());
        assert!(first_item.text.contains("first result"));

        // Second poll succeeds immediately without waiting for another notification or tick.
        let batch2 = inbox.poll()?;
        assert_eq!(batch2.len(), 1);
        let second_item = batch2.first().expect("test: second batch item");
        assert!(second_item.auto_start());
        assert!(second_item.text.contains("second result"));
        Ok(())
    }
}
