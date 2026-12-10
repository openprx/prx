//! Native WhatsApp Web multi-device channel adapter (`wa-rs`).
//!
//! Operates directly over WhatsApp Web's Signal-encrypted WebSocket protocol
//! backed by [`super::whatsapp_storage::RusqliteStore`]. Selected at runtime
//! when `channels_config.whatsapp.session_path` is configured and Cloud API
//! `phone_number_id` is absent.

#[cfg(test)]
mod tests;

use super::traits::{Channel, ChannelMessage, SendMessage};
use super::whatsapp::WHATSAPP_CHANNEL_NAME;
use anyhow::{Result, anyhow};
use async_trait::async_trait;

#[cfg(feature = "whatsapp-web")]
use super::traits::ChatKind;
#[cfg(feature = "whatsapp-web")]
use super::whatsapp_storage::RusqliteStore;
#[cfg(feature = "whatsapp-web")]
use parking_lot::Mutex;
#[cfg(feature = "whatsapp-web")]
use std::sync::Arc;
#[cfg(feature = "whatsapp-web")]
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(feature = "whatsapp-web")]
use uuid::Uuid;

#[cfg(not(feature = "whatsapp-web"))]
const FEATURE_DISABLED_MESSAGE: &str =
    "WhatsApp Web channel requires the 'whatsapp-web' Cargo feature (`cargo build --features whatsapp-web`)";

/// Disconnect contract abstracted over `wa_rs::Client` so listener-drop lifecycle
/// cleanup can be verified deterministically without a remote Noise handshake.
#[cfg(feature = "whatsapp-web")]
#[async_trait]
pub(super) trait ActiveSessionHandle: Send + Sync + 'static {
    async fn disconnect_session(self: Arc<Self>);
}

#[cfg(feature = "whatsapp-web")]
#[async_trait]
impl ActiveSessionHandle for wa_rs::Client {
    async fn disconnect_session(self: Arc<Self>) {
        self.disconnect().await;
    }
}

/// RAII scope guard bound to [`WhatsAppWebChannel::listen`].
///
/// Whenever `listen` exits or is cancelled by the channel supervisor, dropping
/// this guard closes the active WebSocket/keepalive client and aborts the background
/// bot loop so session restarts never leave duplicate connections running.
#[cfg(feature = "whatsapp-web")]
pub(super) struct ListenerCleanupGuard<S: ActiveSessionHandle = wa_rs::Client> {
    pub(super) runner_slot: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    pub(super) client_slot: Arc<Mutex<Option<Arc<S>>>>,
}

#[cfg(feature = "whatsapp-web")]
impl<S: ActiveSessionHandle> Drop for ListenerCleanupGuard<S> {
    fn drop(&mut self) {
        let detached_client = self.client_slot.lock().take();
        if let Some(active_client) = detached_client {
            match tokio::runtime::Handle::try_current() {
                Ok(rt) => {
                    rt.spawn(active_client.disconnect_session());
                }
                Err(_) => {
                    tracing::warn!("WhatsApp Web session dropped without an active Tokio runtime");
                }
            }
        }

        let detached_runner = self.runner_slot.lock().take();
        if let Some(runner) = detached_runner {
            runner.abort();
        }
    }
}

/// Native WhatsApp Web channel backed by `wa-rs` and [`RusqliteStore`].
#[cfg(feature = "whatsapp-web")]
pub struct WhatsAppWebChannel {
    session_db_path: String,
    link_phone: Option<String>,
    link_custom_code: Option<String>,
    permitted_senders: Vec<String>,
    websocket_endpoint: Option<String>,
    sqlite_reader_cap: Option<usize>,
    runner_slot: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    client_slot: Arc<Mutex<Option<Arc<wa_rs::Client>>>>,
}

#[cfg(feature = "whatsapp-web")]
impl std::fmt::Debug for WhatsAppWebChannel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WhatsAppWebChannel")
            .field("session_db_path", &self.session_db_path)
            .field("link_phone_configured", &self.link_phone.is_some())
            .field(
                "link_custom_code",
                &self.link_custom_code.as_ref().map(|_| "[REDACTED]"),
            )
            .field("permitted_senders_len", &self.permitted_senders.len())
            .field("sqlite_reader_cap", &self.sqlite_reader_cap)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "whatsapp-web")]
impl WhatsAppWebChannel {
    /// Create a WhatsApp Web channel configured for QR or pair-code device linking.
    #[must_use]
    pub fn new(
        session_path: String,
        pair_phone: Option<String>,
        pair_code: Option<String>,
        allowed_numbers: Vec<String>,
    ) -> Self {
        Self {
            session_db_path: session_path,
            link_phone: pair_phone,
            link_custom_code: pair_code,
            permitted_senders: allowed_numbers,
            websocket_endpoint: None,
            sqlite_reader_cap: None,
            runner_slot: Arc::new(Mutex::new(None)),
            client_slot: Arc::new(Mutex::new(None)),
        }
    }

    /// Override the upstream WhatsApp Web WebSocket endpoint URL.
    #[must_use]
    pub fn with_ws_url(mut self, ws_url: Option<String>) -> Self {
        self.websocket_endpoint = ws_url;
        self
    }

    /// Override the concurrent WAL reader count for the session SQLite store.
    #[must_use]
    pub const fn with_read_pool_size(mut self, read_pool_size: Option<usize>) -> Self {
        self.sqlite_reader_cap = read_pool_size;
        self
    }

    fn connected_client(&self) -> Result<Arc<wa_rs::Client>> {
        self.client_slot
            .lock()
            .clone()
            .ok_or_else(|| anyhow!("WhatsApp Web session is not connected"))
    }

    /// Verify direct phone-number targets against `permitted_senders`; full JIDs
    /// (such as originating group or LID chat JIDs) pass directly to JID parsing.
    fn check_outbound_target_allowed(&self, target: &str) -> bool {
        if is_qualified_jid(target) {
            return true;
        }
        let normalized = canonical_e164(target);
        caller_matches_allowlist(&normalized, &self.permitted_senders)
    }
}

#[cfg(feature = "whatsapp-web")]
pub(super) fn canonical_e164(raw: &str) -> String {
    let trimmed = raw.trim();
    let user_segment = trimmed.split_once('@').map_or(trimmed, |(user, _)| user);
    let stripped = user_segment.trim_start_matches('+');
    format!("+{stripped}")
}

#[cfg(feature = "whatsapp-web")]
pub(super) fn caller_matches_allowlist(normalized_e164: &str, allowlist: &[String]) -> bool {
    allowlist.iter().any(|entry| entry == "*" || entry == normalized_e164)
}

#[cfg(feature = "whatsapp-web")]
pub(super) fn is_qualified_jid(value: &str) -> bool {
    value.trim().contains('@')
}

#[cfg(feature = "whatsapp-web")]
pub(super) fn parse_recipient_jid(recipient: &str) -> Result<wa_rs_binary::jid::Jid> {
    let trimmed = recipient.trim();
    if trimmed.is_empty() {
        anyhow::bail!("WhatsApp Web recipient must not be empty");
    }

    if trimmed.contains('@') {
        return trimmed
            .parse::<wa_rs_binary::jid::Jid>()
            .map_err(|err| anyhow!("invalid WhatsApp JID `{trimmed}`: {err}"));
    }

    let ascii_digits: String = trimmed.chars().filter(char::is_ascii_digit).collect();
    if ascii_digits.is_empty() {
        anyhow::bail!("WhatsApp Web recipient `{trimmed}` contains no phone digits");
    }

    Ok(wa_rs_binary::jid::Jid::pn(ascii_digits))
}

/// Extract every inline `@`-mentioned JID recorded on text or media-caption
/// protobuf message variants.
#[cfg(feature = "whatsapp-web")]
pub(super) fn collect_inline_mentioned_jids(base_msg: &wa_rs_proto::whatsapp::Message) -> Vec<&str> {
    let mut jids = Vec::new();
    if let Some(ctx) = base_msg
        .extended_text_message
        .as_ref()
        .and_then(|m| m.context_info.as_ref())
    {
        jids.extend(ctx.mentioned_jid.iter().map(String::as_str));
    }
    if let Some(ctx) = base_msg.image_message.as_ref().and_then(|m| m.context_info.as_ref()) {
        jids.extend(ctx.mentioned_jid.iter().map(String::as_str));
    }
    if let Some(ctx) = base_msg.video_message.as_ref().and_then(|m| m.context_info.as_ref()) {
        jids.extend(ctx.mentioned_jid.iter().map(String::as_str));
    }
    if let Some(ctx) = base_msg.document_message.as_ref().and_then(|m| m.context_info.as_ref()) {
        jids.extend(ctx.mentioned_jid.iter().map(String::as_str));
    }
    jids
}

#[cfg(feature = "whatsapp-web")]
pub(super) fn mentioned_jids_match_own_users(mentioned_jids: &[&str], own_user_ids: &[String]) -> bool {
    if mentioned_jids.is_empty() || own_user_ids.is_empty() {
        return false;
    }
    mentioned_jids.iter().any(|raw_jid| {
        let mentioned_user = raw_jid.split_once('@').map_or(*raw_jid, |(user, _)| user);
        own_user_ids.iter().any(|own| own == mentioned_user)
    })
}

#[cfg(feature = "whatsapp-web")]
async fn message_mentions_bot_account(base_msg: &wa_rs_proto::whatsapp::Message, client: &wa_rs::Client) -> bool {
    use wa_rs_binary::jid::JidExt as _;

    let mentioned = collect_inline_mentioned_jids(base_msg);
    if mentioned.is_empty() {
        return false;
    }

    let own_users: Vec<String> = [client.get_pn().await, client.get_lid().await]
        .into_iter()
        .flatten()
        .map(|jid| jid.user().to_owned())
        .collect();
    mentioned_jids_match_own_users(&mentioned, &own_users)
}

#[cfg(feature = "whatsapp-web")]
fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(feature = "whatsapp-web")]
#[async_trait]
impl Channel for WhatsAppWebChannel {
    fn name(&self) -> &str {
        WHATSAPP_CHANNEL_NAME
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        let client = self.connected_client()?;
        if !self.check_outbound_target_allowed(&message.recipient) {
            tracing::warn!(
                recipient = %message.recipient,
                "WhatsApp Web skipped outbound send to recipient outside allowed_numbers"
            );
            return Ok(());
        }

        let target_jid = parse_recipient_jid(&message.recipient)?;
        let proto_body = wa_rs_proto::whatsapp::Message {
            conversation: Some(message.content.clone()),
            ..wa_rs_proto::whatsapp::Message::default()
        };

        let msg_id = client.send_message(target_jid, proto_body).await?;
        tracing::debug!(
            recipient = %message.recipient,
            message_id = %msg_id,
            "WhatsApp Web delivered outbound message"
        );
        Ok(())
    }

    async fn listen(&self, tx: tokio::sync::mpsc::Sender<ChannelMessage>) -> Result<()> {
        use wa_rs::bot::Bot;
        use wa_rs::pair_code::PairCodeOptions;
        use wa_rs::store::{Device, DeviceStore as _};
        use wa_rs_binary::jid::JidExt as _;
        use wa_rs_core::proto_helpers::MessageExt as _;
        use wa_rs_core::types::events::Event;
        use wa_rs_tokio_transport::TokioWebSocketTransportFactory;
        use wa_rs_ureq_http::UreqHttpClient;

        tracing::info!(
            session_db = %self.session_db_path,
            "initializing WhatsApp Web session listener"
        );

        let db_path = self.session_db_path.clone();
        let reader_cap = self.sqlite_reader_cap;
        let sqlite_store =
            crate::runtime::blocking::spawn_blocking(move || RusqliteStore::with_read_pool_size(&db_path, reader_cap))
                .await
                .map_err(|join_err| anyhow!("WhatsApp Web SQLite bootstrap worker aborted: {join_err}"))??;
        let store_backend = Arc::new(sqlite_store);

        let mut local_device = Device::new(Arc::clone(&store_backend) as Arc<dyn wa_rs::store::Backend>);
        if store_backend.exists().await? {
            let persisted = store_backend
                .load()
                .await?
                .ok_or_else(|| anyhow!("WhatsApp Web device record reported present but returned None on load"))?;
            local_device.load_from_serializable(persisted);
            tracing::info!("loaded persisted WhatsApp Web device identity");
        } else {
            tracing::info!("no persisted WhatsApp Web identity found; awaiting QR or pair-code linking");
        }

        let mut ws_transport = TokioWebSocketTransportFactory::new();
        if let Some(ref custom_ws) = self.websocket_endpoint {
            ws_transport = ws_transport.with_url(custom_ws.clone());
        }

        let allowlist = self.permitted_senders.clone();
        let inbound_tx = tx;

        let mut bot_builder = Bot::builder()
            .with_backend(store_backend)
            .with_transport_factory(ws_transport)
            .with_http_client(UreqHttpClient::new())
            .on_event(move |event, client_handle| {
                let sender_tx = inbound_tx.clone();
                let rules = allowlist.clone();
                async move {
                    match event {
                        Event::Message(wa_msg, meta) => {
                            let raw_user = meta.source.sender.user();
                            let sender_e164 = canonical_e164(raw_user);
                            if !caller_matches_allowlist(&sender_e164, &rules) {
                                tracing::warn!(
                                    sender = %sender_e164,
                                    "WhatsApp Web ignored inbound message from unauthorized sender"
                                );
                                return;
                            }

                            let trimmed_body = wa_msg.text_content().unwrap_or("").trim();
                            if trimmed_body.is_empty() {
                                tracing::debug!(
                                    sender = %sender_e164,
                                    "WhatsApp Web skipped empty or non-text inbound event"
                                );
                                return;
                            }

                            let is_group = meta.source.is_group;
                            let reply_jid = meta.source.chat.to_string();
                            let bot_mentioned = is_group
                                && message_mentions_bot_account(wa_msg.get_base_message(), &client_handle).await;

                            let envelope = ChannelMessage {
                                id: Uuid::new_v4().to_string(),
                                channel: WHATSAPP_CHANNEL_NAME.to_owned(),
                                sender: sender_e164,
                                reply_target: reply_jid,
                                content: trimmed_body.to_owned(),
                                timestamp: now_unix_secs(),
                                thread_ts: None,
                                chat_kind: ChatKind::Dm,
                                chat_title: None,
                                sender_display: None,
                                mentioned_uuids: Vec::new(),
                                mentioned: bot_mentioned,
                                is_group_hint: is_group,
                                sender_is_bot: false,
                            };

                            if let Err(err) = sender_tx.send(envelope).await {
                                tracing::error!(
                                    error = %err,
                                    "WhatsApp Web listener could not enqueue inbound ChannelMessage"
                                );
                            }
                        }
                        Event::Connected(_) => {
                            tracing::info!("WhatsApp Web transport connected");
                        }
                        Event::LoggedOut(_) => {
                            tracing::warn!("WhatsApp Web device session logged out remotely");
                        }
                        Event::StreamError(err) => {
                            tracing::error!(error = ?err, "WhatsApp Web stream reported protocol error");
                        }
                        Event::PairingCode { code, .. } => {
                            tracing::info!(
                                pair_code = %code,
                                "WhatsApp Web linking code ready; enter it under WhatsApp > Linked Devices"
                            );
                        }
                        Event::PairingQrCode { code, .. } => {
                            tracing::info!("WhatsApp Web linking QR payload received (WhatsApp > Linked Devices)");
                            tracing::debug!(qr_payload = %code, "WhatsApp Web QR payload");
                        }
                        _ => {}
                    }
                }
            });

        if let Some(ref phone_digits) = self.link_phone {
            tracing::info!("enabling WhatsApp Web pair-code linking flow");
            bot_builder = bot_builder.with_pair_code(PairCodeOptions {
                phone_number: phone_digits.clone(),
                custom_code: self.link_custom_code.clone(),
                ..PairCodeOptions::default()
            });
        } else if self.link_custom_code.is_some() {
            tracing::warn!("WhatsApp Web pair_code configured without pair_phone; custom code ignored");
        }

        let mut bot = bot_builder.build().await?;
        *self.client_slot.lock() = Some(bot.client());
        let _cleanup = ListenerCleanupGuard {
            runner_slot: Arc::clone(&self.runner_slot),
            client_slot: Arc::clone(&self.client_slot),
        };

        let join_handle = bot.run().await?;
        *self.runner_slot.lock() = Some(join_handle);

        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::warn!(error = %err, "ctrl_c listener exited in WhatsApp Web channel; keeping session alive");
            std::future::pending::<()>().await;
        } else {
            tracing::info!("WhatsApp Web channel shutting down on interrupt signal");
        }

        Ok(())
    }

    async fn health_check(&self) -> bool {
        self.runner_slot.lock().is_some()
    }

    async fn start_typing(&self, recipient: &str) -> Result<()> {
        let client = self.connected_client()?;
        if !self.check_outbound_target_allowed(recipient) {
            tracing::warn!(
                recipient = %recipient,
                "WhatsApp Web skipped composing indicator for unauthorized recipient"
            );
            return Ok(());
        }

        let target_jid = parse_recipient_jid(recipient)?;
        client
            .chatstate()
            .send_composing(&target_jid)
            .await
            .map_err(|err| anyhow!("WhatsApp Web failed to transmit composing state: {err}"))?;
        Ok(())
    }

    async fn stop_typing(&self, recipient: &str) -> Result<()> {
        let client = self.connected_client()?;
        if !self.check_outbound_target_allowed(recipient) {
            tracing::warn!(
                recipient = %recipient,
                "WhatsApp Web skipped paused indicator for unauthorized recipient"
            );
            return Ok(());
        }

        let target_jid = parse_recipient_jid(recipient)?;
        client
            .chatstate()
            .send_paused(&target_jid)
            .await
            .map_err(|err| anyhow!("WhatsApp Web failed to transmit paused state: {err}"))?;
        Ok(())
    }
}

/// Compile-compatible fallback stub when `whatsapp-web` is not enabled.
#[cfg(not(feature = "whatsapp-web"))]
#[derive(Debug)]
pub struct WhatsAppWebChannel {
    _disabled: (),
}

#[cfg(not(feature = "whatsapp-web"))]
impl WhatsAppWebChannel {
    #[must_use]
    pub fn new(
        _session_path: String,
        _pair_phone: Option<String>,
        _pair_code: Option<String>,
        _allowed_numbers: Vec<String>,
    ) -> Self {
        Self { _disabled: () }
    }

    #[must_use]
    pub fn with_ws_url(self, _ws_url: Option<String>) -> Self {
        self
    }

    #[must_use]
    pub const fn with_read_pool_size(self, _read_pool_size: Option<usize>) -> Self {
        self
    }
}

#[cfg(not(feature = "whatsapp-web"))]
#[async_trait]
impl Channel for WhatsAppWebChannel {
    fn name(&self) -> &str {
        WHATSAPP_CHANNEL_NAME
    }

    async fn send(&self, _message: &SendMessage) -> Result<()> {
        anyhow::bail!("{FEATURE_DISABLED_MESSAGE}")
    }

    async fn listen(&self, _tx: tokio::sync::mpsc::Sender<ChannelMessage>) -> Result<()> {
        anyhow::bail!("{FEATURE_DISABLED_MESSAGE}")
    }

    async fn health_check(&self) -> bool {
        false
    }

    async fn start_typing(&self, _recipient: &str) -> Result<()> {
        anyhow::bail!("{FEATURE_DISABLED_MESSAGE}")
    }

    async fn stop_typing(&self, _recipient: &str) -> Result<()> {
        anyhow::bail!("{FEATURE_DISABLED_MESSAGE}")
    }
}
