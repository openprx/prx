//! `Lark` / `Feishu` `HTTP` webhook callback verification, routing, and event parsing.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::LarkChannel;
use super::frame::{decode_lark_message_body, remove_feishu_mention_tokens};
use crate::channels::traits::{ChannelMessage, ChatKind};

/// Configuration errors preventing the `Lark` `HTTP` webhook server from starting.
#[derive(Debug, thiserror::Error)]
pub enum LarkWebhookError {
    /// Refuses startup when `channels_config.lark.verification_token` is unset or blank.
    #[error(
        "Lark webhook mode requires `channels_config.lark.verification_token`; without it every event would be accepted"
    )]
    MissingVerificationToken,
    /// Refuses startup when `channels_config.lark.port` is omitted in webhook mode.
    #[error("Lark webhook mode requires `port` to be set in [channels_config.lark]")]
    MissingPort,
}

#[derive(Clone)]
struct WebhookHandlerContext {
    expected_token: Arc<str>,
    parser: Arc<LarkChannel>,
    inbound_tx: mpsc::Sender<ChannelMessage>,
}

/// Extracts the verification token supplied by a `Lark` webhook payload.
///
/// Schema `2.0` callbacks carry the token exclusively at `/header/token`, whereas
/// `url_verification` challenges and legacy schema `1.0` callbacks place it at `/token`.
pub(super) fn extract_presented_token(payload: &serde_json::Value) -> &str {
    let field = if payload.get("schema").and_then(serde_json::Value::as_str) == Some("2.0") {
        payload.pointer("/header/token")
    } else {
        payload.get("token")
    };
    field.and_then(serde_json::Value::as_str).unwrap_or("")
}

/// Performs constant-time verification of the incoming webhook payload token against `expected`.
pub(super) fn verify_webhook_token(expected: &str, payload: &serde_json::Value) -> bool {
    if expected.is_empty() {
        return false;
    }
    let candidate = extract_presented_token(payload);
    crate::security::pairing::constant_time_eq(candidate, expected)
}

async fn handle_lark_callback(
    State(ctx): State<WebhookHandlerContext>,
    Json(payload): Json<serde_json::Value>,
) -> Response {
    if !verify_webhook_token(&ctx.expected_token, &payload) {
        tracing::warn!("Lark webhook: rejected request with invalid verification token");
        return (StatusCode::FORBIDDEN, "invalid token").into_response();
    }

    if let Some(challenge_code) = payload.get("challenge").and_then(serde_json::Value::as_str) {
        let reply = serde_json::json!({ "challenge": challenge_code });
        return (StatusCode::OK, Json(reply)).into_response();
    }

    for message in ctx.parser.parse_event_payload(&payload) {
        if ctx.inbound_tx.send(message).await.is_err() {
            tracing::warn!("Lark webhook: inbound dispatch channel closed");
            break;
        }
    }

    (StatusCode::OK, "ok").into_response()
}

impl LarkChannel {
    /// Parses a `Lark` event callback JSON payload into zero or more [`ChannelMessage`] items.
    #[must_use]
    pub fn parse_event_payload(&self, payload: &serde_json::Value) -> Vec<ChannelMessage> {
        let event_kind = payload
            .pointer("/header/event_type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if event_kind != "im.message.receive_v1" {
            return Vec::new();
        }

        let Some(event_node) = payload.get("event") else {
            return Vec::new();
        };

        let sender_type = event_node
            .pointer("/sender/sender_type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if matches!(sender_type, "app" | "bot") {
            return Vec::new();
        }

        let sender_open_id = event_node
            .pointer("/sender/sender_id/open_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if sender_open_id.is_empty() {
            return Vec::new();
        }

        if !self.allows_open_id(sender_open_id) {
            tracing::warn!(open_id = %sender_open_id, "Lark: ignoring message from unauthorized user");
            return Vec::new();
        }

        let chat_type = event_node
            .pointer("/message/chat_type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if chat_type == "group" {
            let has_mention = event_node
                .pointer("/message/mentions")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|list| !list.is_empty());
            if !has_mention {
                return Vec::new();
            }
        }

        let msg_type = event_node
            .pointer("/message/message_type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let raw_content = event_node
            .pointer("/message/content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");

        let Some(decoded_text) = decode_lark_message_body(msg_type, raw_content) else {
            return Vec::new();
        };
        let normalized_text = if chat_type == "group" {
            let stripped = remove_feishu_mention_tokens(&decoded_text).trim().to_string();
            if stripped.is_empty() {
                return Vec::new();
            }
            stripped
        } else {
            decoded_text
        };

        let created_secs = event_node
            .pointer("/message/create_time")
            .and_then(serde_json::Value::as_str)
            .and_then(|raw_ms| raw_ms.parse::<u64>().ok())
            .map_or_else(
                || {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs()
                },
                |millis| millis / 1_000,
            );

        let conversation_id = event_node
            .pointer("/message/chat_id")
            .and_then(serde_json::Value::as_str)
            .filter(|cid| !cid.is_empty())
            .unwrap_or(sender_open_id);

        vec![ChannelMessage {
            id: Uuid::new_v4().to_string(),
            sender: conversation_id.to_string(),
            reply_target: conversation_id.to_string(),
            content: normalized_text,
            channel: "lark".to_string(),
            timestamp: created_secs,
            chat_kind: ChatKind::Dm,
            chat_title: None,
            sender_display: None,
            thread_ts: None,
            mentioned_uuids: Vec::new(),
            mentioned: false,
            is_group_hint: false,
            sender_is_bot: false,
        }]
    }

    pub(super) fn build_webhook_router(
        &self,
        inbound_tx: mpsc::Sender<ChannelMessage>,
    ) -> Result<Router, LarkWebhookError> {
        if self.verification_token.trim().is_empty() {
            return Err(LarkWebhookError::MissingVerificationToken);
        }

        let mut cloned = Self::new(
            self.app_id.clone(),
            self.app_secret.clone(),
            self.verification_token.clone(),
            None,
            self.allowed_users.clone(),
        );
        cloned.use_feishu = self.use_feishu;
        cloned.receive_mode = self.receive_mode.clone();

        let ctx = WebhookHandlerContext {
            expected_token: Arc::from(self.verification_token.as_str()),
            parser: Arc::new(cloned),
            inbound_tx,
        };

        Ok(Router::new().route("/lark", post(handle_lark_callback)).with_state(ctx))
    }

    /// Runs the `HTTP` event callback listener on `0.0.0.0:<port>` until shut down.
    ///
    /// # Errors
    ///
    /// Returns [`LarkWebhookError`] if `verification_token` or `port` is missing,
    /// or an I/O error if binding or serving the listener fails.
    pub async fn listen_http(&self, tx: mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        let router = self.build_webhook_router(tx)?;
        let listen_port = self.port.ok_or(LarkWebhookError::MissingPort)?;

        let bind_addr = SocketAddr::from(([0, 0, 0, 0], listen_port));
        tracing::info!("Lark: starting HTTP webhook listener on {bind_addr}");

        let listener = TcpListener::bind(bind_addr).await?;
        super::super::webhook_server::serve_until_dropped(listener, router).await?;
        Ok(())
    }
}
