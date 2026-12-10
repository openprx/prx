//! Nextcloud Talk bot webhook HMAC-SHA256 verification and activity payload decoding.

use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use sha2::Sha256;
use uuid::Uuid;

use super::NextcloudTalkChannel;
use crate::channels::traits::{ChannelMessage, ChatKind};

type HmacSha256 = Hmac<Sha256>;

const MILLISECOND_EPOCH_CUTOFF: u64 = 1_000_000_000_000;

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn coerce_epoch_secs(raw_field: Option<&serde_json::Value>) -> u64 {
    let parsed = match raw_field {
        Some(serde_json::Value::Number(num)) => num.as_u64(),
        Some(serde_json::Value::String(text)) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
    .unwrap_or_else(current_unix_secs);

    if parsed > MILLISECOND_EPOCH_CUTOFF {
        parsed / 1_000
    } else {
        parsed
    }
}

fn json_scalar_as_id(raw_field: Option<&serde_json::Value>) -> Option<String> {
    match raw_field {
        Some(serde_json::Value::String(text)) if !text.is_empty() => Some(text.clone()),
        Some(serde_json::Value::Number(num)) => Some(num.to_string()),
        _ => None,
    }
}

fn extract_non_empty_str<'a>(
    primary: Option<&'a serde_json::Value>,
    fallback: Option<&'a serde_json::Value>,
) -> Option<&'a str> {
    primary
        .and_then(serde_json::Value::as_str)
        .or_else(|| fallback.and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// Verify Nextcloud Talk bot webhook authenticity (`X-Nextcloud-Talk-Random` + `X-Nextcloud-Talk-Signature`).
///
/// Per the Nextcloud Talk Bot API contract, the signature is the hex-encoded
/// `HMAC_SHA256(secret, random_header + raw_request_body)`.
#[must_use]
pub fn verify_nextcloud_talk_signature(secret: &str, random: &str, body: &str, signature: &str) -> bool {
    let nonce = random.trim();
    if nonce.is_empty() {
        tracing::warn!("Nextcloud Talk webhook rejected empty X-Nextcloud-Talk-Random header");
        return false;
    }

    let trimmed_sig = signature.trim();
    let hex_digest = trimmed_sig.strip_prefix("sha256=").unwrap_or(trimmed_sig).trim();
    let Ok(provided_digest) = hex::decode(hex_digest) else {
        tracing::warn!("Nextcloud Talk webhook rejected malformed hex signature");
        return false;
    };

    let Ok(mut verifier) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    verifier.update(nonce.as_bytes());
    verifier.update(body.as_bytes());
    verifier.verify_slice(&provided_digest).is_ok()
}

impl NextcloudTalkChannel {
    /// Decode a Nextcloud Talk bot webhook JSON event into zero or one inbound [`ChannelMessage`].
    #[must_use]
    pub fn parse_webhook_payload(&self, payload: &serde_json::Value) -> Vec<ChannelMessage> {
        if let Some(activity_kind) = payload.get("type").and_then(serde_json::Value::as_str) {
            if !activity_kind.eq_ignore_ascii_case("message") {
                tracing::debug!(activity_kind, "Nextcloud Talk webhook ignored non-message event");
                return Vec::new();
            }
        }

        let Some(msg_node) = payload.get("message") else {
            return Vec::new();
        };

        let Some(room_token) = extract_non_empty_str(
            payload.get("object").and_then(|obj| obj.get("token")),
            msg_node.get("token"),
        ) else {
            tracing::warn!("Nextcloud Talk webhook missing conversation token");
            return Vec::new();
        };

        let actor_category = extract_non_empty_str(msg_node.get("actorType"), payload.get("actorType")).unwrap_or("");
        if actor_category.eq_ignore_ascii_case("bots") {
            tracing::debug!("Nextcloud Talk webhook ignored bot-authored event");
            return Vec::new();
        }

        let Some(actor_id) = extract_non_empty_str(msg_node.get("actorId"), payload.get("actorId")) else {
            tracing::warn!("Nextcloud Talk webhook missing actorId");
            return Vec::new();
        };

        if !self.allows_actor(actor_id) {
            tracing::warn!(
                actor = actor_id,
                "Nextcloud Talk webhook dropped message from actor outside allowed_users"
            );
            return Vec::new();
        }

        let msg_subtype = msg_node
            .get("messageType")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("comment");
        if !msg_subtype.eq_ignore_ascii_case("comment") {
            tracing::debug!(msg_subtype, "Nextcloud Talk webhook skipped non-comment message");
            return Vec::new();
        }

        let is_system_notice = msg_node
            .get("systemMessage")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|tag| !tag.trim().is_empty());
        if is_system_notice {
            tracing::debug!("Nextcloud Talk webhook skipped system event notice");
            return Vec::new();
        }

        let Some(body_text) = msg_node
            .get("message")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            return Vec::new();
        };

        let msg_id = json_scalar_as_id(msg_node.get("id")).unwrap_or_else(|| Uuid::new_v4().to_string());
        let timestamp = coerce_epoch_secs(msg_node.get("timestamp"));

        vec![ChannelMessage {
            id: msg_id,
            sender: actor_id.to_owned(),
            reply_target: room_token.to_owned(),
            content: body_text.to_owned(),
            channel: "nextcloud_talk".to_owned(),
            timestamp,
            chat_kind: ChatKind::Dm,
            ..ChannelMessage::default()
        }]
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const FIXTURE_SECRET: &str = "prx_nextcloud_fixture_secret";

    fn compute_digest(secret: &str, random: &str, body: &str) -> String {
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("test: valid HMAC secret");
        mac.update(random.as_bytes());
        mac.update(body.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    fn channel_with_allowlist(users: &[&str]) -> NextcloudTalkChannel {
        NextcloudTalkChannel::new(
            "https://nc.example.com".to_owned(),
            "app-tok".to_owned(),
            users.iter().map(|s| (*s).to_owned()).collect(),
        )
    }

    #[test]
    fn parses_standard_comment_and_converts_numeric_id() {
        let adapter = channel_with_allowlist(&["user_a"]);
        let event = json!({
            "type": "message",
            "object": {
                "id": "19",
                "token": "room_abc",
                "type": "room"
            },
            "message": {
                "id": 904,
                "token": "room_abc",
                "actorType": "users",
                "actorId": "user_a",
                "timestamp": 1_740_000_123,
                "messageType": "comment",
                "systemMessage": "",
                "message": "  Deploy check passed  "
            }
        });

        let decoded = adapter.parse_webhook_payload(&event);
        assert_eq!(decoded.len(), 1, "valid comment should yield one message");
        let msg = decoded.first().expect("test: first message present");
        assert_eq!(msg.id, "904", "numeric message id should convert to string");
        assert_eq!(msg.sender, "user_a");
        assert_eq!(msg.reply_target, "room_abc");
        assert_eq!(msg.content, "Deploy check passed", "message text should be trimmed");
        assert_eq!(msg.channel, "nextcloud_talk");
        assert_eq!(msg.timestamp, 1_740_000_123);
    }

    #[test]
    fn scales_millisecond_timestamps_down_to_seconds() {
        let adapter = channel_with_allowlist(&["*"]);
        let event = json!({
            "type": "message",
            "object": { "token": "room_ms" },
            "message": {
                "actorType": "users",
                "actorId": "prx_user",
                "timestamp": 1_740_000_500_987_u64,
                "message": "ping"
            }
        });

        let decoded = adapter.parse_webhook_payload(&event);
        let msg = decoded.first().expect("test: decoded message");
        assert_eq!(
            msg.timestamp, 1_740_000_500,
            "millisecond timestamps must divide down to whole seconds"
        );
    }

    #[test]
    fn filters_non_message_bot_unauthorized_and_system_events() {
        let adapter = channel_with_allowlist(&["user_a"]);

        let room_event = json!({
            "type": "room",
            "object": { "token": "room_1" },
            "message": { "actorType": "users", "actorId": "user_a", "message": "hi" }
        });
        assert!(
            adapter.parse_webhook_payload(&room_event).is_empty(),
            "non-message event types must be ignored"
        );

        let bot_echo = json!({
            "type": "message",
            "object": { "token": "room_1" },
            "message": { "actorType": "bots", "actorId": "user_a", "message": "bot output" }
        });
        assert!(
            adapter.parse_webhook_payload(&bot_echo).is_empty(),
            "bot-originated events must be ignored to prevent loops"
        );

        let unauthorized = json!({
            "type": "message",
            "object": { "token": "room_1" },
            "message": { "actorType": "users", "actorId": "user_b", "message": "hi" }
        });
        assert!(
            adapter.parse_webhook_payload(&unauthorized).is_empty(),
            "unlisted actors must be dropped"
        );

        let system_join = json!({
            "type": "message",
            "object": { "token": "room_1" },
            "message": {
                "actorType": "users",
                "actorId": "user_a",
                "messageType": "comment",
                "systemMessage": "user_joined",
                "message": "joined"
            }
        });
        assert!(
            adapter.parse_webhook_payload(&system_join).is_empty(),
            "events carrying systemMessage tags must be dropped"
        );
    }

    #[test]
    fn signature_verifier_accepts_valid_hmac_and_rejects_missing_random_or_bad_sig() {
        let random_nonce = "9f82c10d44a1";
        let raw_body = r#"{"type":"message"}"#;
        let digest = compute_digest(FIXTURE_SECRET, random_nonce, raw_body);

        assert!(
            verify_nextcloud_talk_signature(FIXTURE_SECRET, random_nonce, raw_body, &digest),
            "valid signature must pass"
        );
        assert!(
            verify_nextcloud_talk_signature(FIXTURE_SECRET, random_nonce, raw_body, &format!("sha256={digest}")),
            "sha256=-prefixed signature must pass"
        );
        assert!(
            !verify_nextcloud_talk_signature(FIXTURE_SECRET, "   ", raw_body, &digest),
            "blank random nonce header must be rejected"
        );
        assert!(
            !verify_nextcloud_talk_signature(FIXTURE_SECRET, random_nonce, raw_body, "00112233"),
            "mismatched digest must be rejected"
        );
    }
}
