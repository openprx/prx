//! QQ Official Bot Gateway WebSocket protocol loop, heartbeating, and event dispatch.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

use super::client::QQChannel;
use crate::channels::traits::{Channel, ChannelMessage, ChatKind};

const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 41_250;
/// `PUBLIC_GUILD_MESSAGES (1 << 30)` combined with `C2C_MESSAGE_CREATE | GROUP_AT_MESSAGE_CREATE (1 << 25)`.
const QQ_GATEWAY_INTENTS: u64 = (1_u64 << 25) | (1_u64 << 30);

const OP_DISPATCH: u64 = 0;
const OP_HEARTBEAT: u64 = 1;
const OP_IDENTIFY: u64 = 2;
const OP_RECONNECT: u64 = 7;
const OP_INVALID_SESSION: u64 = 9;

struct DecodedDispatch<'a> {
    message_id: &'a str,
    sender_openid: &'a str,
    reply_target: String,
    body: String,
}

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn parse_hello_heartbeat_ms(frame_text: &str) -> Result<u64> {
    let parsed: serde_json::Value = serde_json::from_str(frame_text)?;
    let millis = parsed
        .get("d")
        .and_then(|d| d.get("heartbeat_interval"))
        .and_then(serde_json::Value::as_u64)
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_HEARTBEAT_INTERVAL_MS);
    Ok(millis)
}

fn build_identify_payload(access_token: &str) -> String {
    json!({
        "op": OP_IDENTIFY,
        "d": {
            "token": format!("QQBot {access_token}"),
            "intents": QQ_GATEWAY_INTENTS,
            "properties": {
                "os": "linux",
                "browser": "prx",
                "device": "prx",
            }
        }
    })
    .to_string()
}

fn build_heartbeat_payload(last_seq: Option<i64>) -> String {
    let seq_val = last_seq.map_or(serde_json::Value::Null, |seq| json!(seq));
    json!({
        "op": OP_HEARTBEAT,
        "d": seq_val,
    })
    .to_string()
}

fn decode_qq_dispatch<'a>(event_name: &str, data: &'a serde_json::Value) -> Option<DecodedDispatch<'a>> {
    let message_id = data.get("id").and_then(serde_json::Value::as_str).unwrap_or_default();
    let trimmed_body = data
        .get("content")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())?;

    match event_name {
        "C2C_MESSAGE_CREATE" => {
            let author = data.get("author");
            let fallback_id = author
                .and_then(|a| a.get("id"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            let sender_openid = author
                .and_then(|a| a.get("user_openid"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or(fallback_id);

            Some(DecodedDispatch {
                message_id,
                sender_openid,
                reply_target: format!("user:{sender_openid}"),
                body: trimmed_body.to_owned(),
            })
        }
        "GROUP_AT_MESSAGE_CREATE" => {
            let sender_openid = data
                .get("author")
                .and_then(|a| a.get("member_openid"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            let group_openid = data
                .get("group_openid")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");

            Some(DecodedDispatch {
                message_id,
                sender_openid,
                reply_target: format!("group:{group_openid}"),
                body: trimmed_body.to_owned(),
            })
        }
        _ => None,
    }
}

impl QQChannel {
    pub(super) async fn drive_gateway_loop(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        tracing::info!("QQ adapter acquiring OAuth2 token");
        let access_token = self.active_access_token().await?;

        tracing::info!("QQ adapter resolving Gateway WebSocket URL");
        let gateway_url = self.discover_gateway_url(&access_token).await?;

        tracing::info!("QQ adapter connecting to Gateway WebSocket");
        let socket = super::connect_qq_gateway_socket(&gateway_url).await?;
        let (mut sink, mut stream) = socket.split();

        let initial_frame = stream
            .next()
            .await
            .ok_or_else(|| anyhow!("QQ Gateway closed before sending Hello frame"))??;
        let heartbeat_ms = parse_hello_heartbeat_ms(&initial_frame.to_string())?;

        let identify_text = build_identify_payload(&access_token);
        sink.send(Message::Text(identify_text.into())).await?;
        tracing::info!(heartbeat_ms, "QQ Gateway session identified");

        let mut last_sequence: Option<i64> = None;
        let beat_period = Duration::from_millis(heartbeat_ms);
        let mut heartbeat_timer = tokio::time::interval_at(Instant::now() + beat_period, beat_period);

        loop {
            tokio::select! {
                _ = heartbeat_timer.tick() => {
                    let hb_frame = build_heartbeat_payload(last_sequence);
                    if sink.send(Message::Text(hb_frame.into())).await.is_err() {
                        break;
                    }
                }
                incoming = stream.next() => {
                    crate::channels::activity::record_upstream(self.name());

                    let frame_text = match incoming {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Close(_))) | None => break,
                        _ => continue,
                    };

                    let Ok(envelope) = serde_json::from_str::<serde_json::Value>(frame_text.as_ref()) else {
                        continue;
                    };

                    if let Some(seq) = envelope.get("s").and_then(serde_json::Value::as_i64) {
                        last_sequence = Some(seq);
                    }

                    let opcode = envelope.get("op").and_then(serde_json::Value::as_u64).unwrap_or(OP_DISPATCH);
                    match opcode {
                        OP_HEARTBEAT => {
                            let hb_frame = build_heartbeat_payload(last_sequence);
                            if sink.send(Message::Text(hb_frame.into())).await.is_err() {
                                break;
                            }
                            continue;
                        }
                        OP_RECONNECT => {
                            tracing::warn!("QQ Gateway requested reconnect (opcode 7)");
                            break;
                        }
                        OP_INVALID_SESSION => {
                            tracing::warn!("QQ Gateway reported invalid session (opcode 9)");
                            break;
                        }
                        OP_DISPATCH => {}
                        _ => continue,
                    }

                    let event_kind = envelope.get("t").and_then(serde_json::Value::as_str).unwrap_or_default();
                    let Some(event_data) = envelope.get("d") else {
                        continue;
                    };
                    let Some(dispatch) = decode_qq_dispatch(event_kind, event_data) else {
                        continue;
                    };

                    if self.seen_or_insert_message(dispatch.message_id).await {
                        continue;
                    }

                    if !self.allows_user(dispatch.sender_openid) {
                        tracing::warn!(
                            event_kind,
                            sender = dispatch.sender_openid,
                            "QQ adapter ignored message from unauthorized openid"
                        );
                        continue;
                    }

                    let inbound_msg = ChannelMessage {
                        id: Uuid::new_v4().to_string(),
                        sender: dispatch.sender_openid.to_owned(),
                        reply_target: dispatch.reply_target,
                        content: dispatch.body,
                        channel: "qq".to_owned(),
                        timestamp: epoch_secs(),
                        chat_kind: ChatKind::Dm,
                        ..ChannelMessage::default()
                    };

                    if tx.send(inbound_msg).await.is_err() {
                        tracing::warn!("QQ inbound receiver closed; stopping gateway loop");
                        break;
                    }
                }
            }
        }

        bail!("QQ Gateway WebSocket session terminated")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_interval_and_heartbeat_frames_serialize_expected_fields() {
        let hello = r#"{"op":10,"d":{"heartbeat_interval":45000}}"#;
        assert_eq!(parse_hello_heartbeat_ms(hello).expect("test: valid hello JSON"), 45_000);
        assert_eq!(
            parse_hello_heartbeat_ms(r#"{"op":10,"d":{}}"#).expect("test: fallback hello JSON"),
            DEFAULT_HEARTBEAT_INTERVAL_MS
        );

        let hb_null: serde_json::Value =
            serde_json::from_str(&build_heartbeat_payload(None)).expect("test: valid heartbeat JSON");
        assert_eq!(hb_null.get("op").and_then(serde_json::Value::as_u64), Some(1));
        assert!(hb_null.get("d").is_some_and(serde_json::Value::is_null));

        let hb_seq: serde_json::Value =
            serde_json::from_str(&build_heartbeat_payload(Some(17))).expect("test: valid heartbeat JSON");
        assert_eq!(hb_seq.get("d").and_then(serde_json::Value::as_i64), Some(17));
    }

    #[test]
    fn c2c_and_group_dispatches_extract_openids_and_targets() {
        let c2c_data = json!({
            "id": "msg-c2c-1",
            "content": "  hello bot  ",
            "author": {
                "id": "legacy_id",
                "user_openid": "u_open_99"
            }
        });
        let c2c = decode_qq_dispatch("C2C_MESSAGE_CREATE", &c2c_data).expect("test: valid C2C event");
        assert_eq!(c2c.message_id, "msg-c2c-1");
        assert_eq!(c2c.sender_openid, "u_open_99");
        assert_eq!(c2c.reply_target, "user:u_open_99");
        assert_eq!(c2c.body, "hello bot");

        let group_data = json!({
            "id": "msg-grp-2",
            "content": "  @bot status  ",
            "group_openid": "grp_open_77",
            "author": {
                "member_openid": "mem_open_55"
            }
        });
        let grp = decode_qq_dispatch("GROUP_AT_MESSAGE_CREATE", &group_data).expect("test: valid group event");
        assert_eq!(grp.message_id, "msg-grp-2");
        assert_eq!(grp.sender_openid, "mem_open_55");
        assert_eq!(grp.reply_target, "group:grp_open_77");
        assert_eq!(grp.body, "@bot status");

        let blank_data = json!({
            "id": "msg-empty",
            "content": "   ",
            "author": { "user_openid": "u_open_99" }
        });
        assert!(
            decode_qq_dispatch("C2C_MESSAGE_CREATE", &blank_data).is_none(),
            "whitespace-only content must be skipped"
        );
    }
}
