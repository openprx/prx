//! `DingTalk` Stream Mode `WebSocket` frame loop, callback parsing, and deduplication.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};
use uuid::Uuid;

use super::client::{CALLBACK_DEDUP_WINDOW, DingTalkChannel, FallbackRecipient, ReplyDestination};
use crate::channels::traits::{Channel, ChannelMessage, ChatKind};

pub(super) type DingTalkWsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

impl DingTalkChannel {
    /// Runs the Stream Mode `WebSocket` event loop until the peer closes or errors.
    pub(super) async fn drive_stream_socket(
        &self,
        socket: DingTalkWsStream,
        tx: mpsc::Sender<ChannelMessage>,
    ) -> anyhow::Result<()> {
        let (mut sink, mut source) = socket.split();
        tracing::info!("DingTalk: Stream Mode listener active");

        while let Some(frame_result) = source.next().await {
            crate::channels::activity::record_upstream(self.name());

            let raw_text = match frame_result {
                Ok(Message::Text(text)) => text,
                Ok(Message::Close(_)) => {
                    tracing::info!("DingTalk: peer closed Stream Mode WebSocket");
                    break;
                }
                Err(err) => {
                    tracing::warn!("DingTalk: Stream Mode socket read failed: {err}");
                    break;
                }
                _ => continue,
            };

            let Ok(envelope) = serde_json::from_str::<serde_json::Value>(raw_text.as_ref()) else {
                continue;
            };

            let kind = envelope.get("type").and_then(serde_json::Value::as_str).unwrap_or("");
            let header_msg_id = envelope
                .pointer("/headers/messageId")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");

            match kind {
                "SYSTEM" => {
                    let reply = build_stream_ack_json(header_msg_id);
                    if let Err(err) = sink.send(Message::Text(reply.into())).await {
                        tracing::warn!("DingTalk: failed to send SYSTEM heartbeat reply: {err}");
                        break;
                    }
                }
                "EVENT" | "CALLBACK"
                    if !self
                        .process_callback_envelope(&envelope, header_msg_id, &mut sink, &tx)
                        .await =>
                {
                    break;
                }
                _ => {}
            }
        }

        anyhow::bail!("DingTalk Stream Mode WebSocket closed")
    }

    /// Processes a single `EVENT` or `CALLBACK` envelope.
    ///
    /// Returns `false` only if the internal channel receiver `tx` has closed.
    async fn process_callback_envelope<S>(
        &self,
        envelope: &serde_json::Value,
        header_msg_id: &str,
        sink: &mut S,
        tx: &mpsc::Sender<ChannelMessage>,
    ) -> bool
    where
        S: futures_util::Sink<Message> + Unpin,
    {
        let Some(callback_body) = decode_callback_data(envelope) else {
            tracing::debug!("DingTalk: callback envelope lacked valid JSON data");
            return true;
        };

        let message_text = callback_body
            .pointer("/text/content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        if message_text.is_empty() {
            return true;
        }

        let staff_id = callback_body
            .get("senderStaffId")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        if !self.allows_sender(staff_id) {
            tracing::warn!(sender = %staff_id, "DingTalk: dropping message from unauthorized staff id");
            return true;
        }

        let reply_key = select_conversation_target(&callback_body, staff_id);
        if let Some(destination) = extract_reply_destination(&callback_body, staff_id, &self.client_id) {
            let mut routes = self.reply_routes.write().await;
            routes.insert(reply_key.clone(), destination.clone());
            routes.insert(staff_id.to_string(), destination);
        }

        let ack_payload = build_stream_ack_json(header_msg_id);
        let _ = sink.send(Message::Text(ack_payload.into())).await;

        let resolved_id = match callback_body
            .get("msgId")
            .and_then(serde_json::Value::as_str)
            .filter(|id| !id.is_empty())
        {
            Some(msg_id) => {
                if self.record_or_detect_duplicate(msg_id).await {
                    tracing::debug!(msg_id = %msg_id, "DingTalk: skipping duplicate callback delivery");
                    return true;
                }
                msg_id.to_string()
            }
            None => {
                tracing::warn!("DingTalk: callback payload missing msgId; generating synthetic id");
                Uuid::new_v4().to_string()
            }
        };

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let outbound = ChannelMessage {
            id: resolved_id,
            sender: staff_id.to_string(),
            reply_target: reply_key,
            content: message_text.to_string(),
            channel: "dingtalk".to_string(),
            timestamp: now_secs,
            chat_kind: ChatKind::Dm,
            chat_title: None,
            sender_display: None,
            thread_ts: None,
            mentioned_uuids: Vec::new(),
            mentioned: false,
            is_group_hint: false,
            sender_is_bot: false,
        };

        if tx.send(outbound).await.is_err() {
            tracing::warn!("DingTalk: inbound dispatch channel closed");
            return false;
        }
        true
    }

    /// Records `msg_id` and returns `true` if it was already observed within [`CALLBACK_DEDUP_WINDOW`].
    pub(super) async fn record_or_detect_duplicate(&self, msg_id: &str) -> bool {
        let now = Instant::now();
        let mut seen = self.delivered_ids.write().await;
        seen.retain(|_, recorded_at| now.saturating_duration_since(*recorded_at) < CALLBACK_DEDUP_WINDOW);
        if seen.contains_key(msg_id) {
            return true;
        }
        seen.insert(msg_id.to_string(), now);
        false
    }
}

/// Builds the Stream Mode `200 OK` acknowledgement JSON frame for `message_id`.
pub(super) fn build_stream_ack_json(message_id: &str) -> String {
    serde_json::json!({
        "code": 200,
        "headers": {
            "contentType": "application/json",
            "messageId": message_id,
        },
        "message": "OK",
        "data": "",
    })
    .to_string()
}

/// Extracts the inner callback JSON object from `frame.data` (either JSON string or inline object).
pub(super) fn decode_callback_data(frame: &serde_json::Value) -> Option<serde_json::Value> {
    match frame.get("data")? {
        serde_json::Value::String(encoded) => serde_json::from_str(encoded).ok(),
        object @ serde_json::Value::Object(_) => Some(object.clone()),
        _ => None,
    }
}

/// Returns `true` when `conversationType` denotes a 1:1 direct chat (`"1"` or `1`, default `true`).
pub(super) fn is_direct_conversation(callback_data: &serde_json::Value) -> bool {
    let Some(raw_kind) = callback_data.get("conversationType") else {
        return true;
    };
    if let Some(as_text) = raw_kind.as_str() {
        return as_text == "1";
    }
    if let Some(as_num) = raw_kind.as_i64() {
        return as_num == 1;
    }
    true
}

/// Resolves the reply target key: `staff_id` for 1:1 chats, `conversationId` for group chats.
pub(super) fn select_conversation_target(callback_data: &serde_json::Value, staff_id: &str) -> String {
    if is_direct_conversation(callback_data) {
        return staff_id.to_string();
    }
    callback_data
        .get("conversationId")
        .and_then(serde_json::Value::as_str)
        .filter(|cid| !cid.is_empty())
        .unwrap_or(staff_id)
        .to_string()
}

/// Extracts [`ReplyDestination`] from a chatbot callback payload when `sessionWebhook` is present.
pub(super) fn extract_reply_destination(
    callback_data: &serde_json::Value,
    staff_id: &str,
    fallback_robot_code: &str,
) -> Option<ReplyDestination> {
    let webhook_url = callback_data
        .get("sessionWebhook")
        .and_then(serde_json::Value::as_str)
        .filter(|url| !url.is_empty())?
        .to_string();

    let expires_unix_ms = callback_data.get("sessionWebhookExpiredTime").and_then(|val| {
        val.as_u64()
            .or_else(|| val.as_i64().and_then(|signed| u64::try_from(signed).ok()))
            .or_else(|| val.as_str().and_then(|text| text.trim().parse::<u64>().ok()))
    });

    let robot_code = callback_data
        .get("robotCode")
        .and_then(serde_json::Value::as_str)
        .filter(|code| !code.is_empty())
        .unwrap_or(fallback_robot_code)
        .to_string();

    let fallback = callback_data
        .get("conversationId")
        .and_then(serde_json::Value::as_str)
        .filter(|cid| !cid.is_empty() && !is_direct_conversation(callback_data))
        .map_or_else(
            || FallbackRecipient::DirectStaff {
                staff_id: staff_id.to_string(),
            },
            |open_cid| FallbackRecipient::GroupConversation {
                open_conversation_id: open_cid.to_string(),
            },
        );

    Some(ReplyDestination {
        webhook_url,
        expires_unix_ms,
        robot_code,
        fallback,
    })
}
