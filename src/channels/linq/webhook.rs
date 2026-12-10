//! Linq Partner v3 webhook HMAC verification and inbound event decoding.

use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use sha2::Sha256;
use uuid::Uuid;

use super::LinqChannel;
use crate::channels::traits::{ChannelMessage, ChatKind};
use crate::media::{MediaCategory, type_id};

type HmacSha256 = Hmac<Sha256>;

const WEBHOOK_REPLAY_WINDOW_SECS: u64 = 300;
const INBOUND_EVENT_KIND: &str = "message.received";

fn epoch_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn normalize_e164(raw_phone: &str) -> String {
    if raw_phone.starts_with('+') {
        raw_phone.to_owned()
    } else {
        format!("+{raw_phone}")
    }
}

fn parse_created_at_epoch(raw_iso: Option<&str>) -> u64 {
    raw_iso
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .and_then(|parsed| u64::try_from(parsed.timestamp()).ok())
        .unwrap_or_else(epoch_now_secs)
}

fn render_image_part_marker(part: &serde_json::Value) -> Option<String> {
    let remote_ref = part
        .get("url")
        .or_else(|| part.get("value"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|candidate| !candidate.is_empty())?;

    let declared_mime = part
        .get("mime_type")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase();

    if type_id::category_for_mime(&declared_mime) != Some(MediaCategory::Image) {
        return None;
    }

    Some(format!("[IMAGE:{remote_ref}]"))
}

fn render_message_part(part: &serde_json::Value) -> Option<String> {
    let kind = part.get("type").and_then(serde_json::Value::as_str)?;
    match kind {
        "text" => part.get("value").and_then(serde_json::Value::as_str).map(str::to_owned),
        "media" | "image" => {
            let marker = render_image_part_marker(part);
            if marker.is_none() {
                tracing::debug!(part_kind = kind, "Linq webhook ignored non-image media attachment");
            }
            marker
        }
        other => {
            tracing::debug!(part_kind = other, "Linq webhook ignored unsupported message part");
            None
        }
    }
}

/// Validate a Linq `X-Webhook-Signature` HMAC-SHA256 digest and timestamp freshness.
///
/// Linq computes `HMAC_SHA256(secret, "{timestamp}.{body}")` and transmits the
/// hex digest (optionally prefixed with `sha256=`). Timestamps outside a 300-second
/// window around the current UTC clock are rejected.
#[must_use]
pub fn verify_linq_signature(secret: &str, body: &str, timestamp: &str, signature: &str) -> bool {
    let Ok(header_epoch) = timestamp.parse::<i64>() else {
        tracing::warn!("Linq webhook rejected malformed timestamp header");
        return false;
    };

    let current_epoch = chrono::Utc::now().timestamp();
    if (current_epoch - header_epoch).unsigned_abs() > WEBHOOK_REPLAY_WINDOW_SECS {
        tracing::warn!(
            header_epoch,
            current_epoch,
            "Linq webhook rejected timestamp outside 300s replay window"
        );
        return false;
    }

    let trimmed_sig = signature.trim();
    let hex_digest = trimmed_sig.strip_prefix("sha256=").unwrap_or(trimmed_sig).trim();
    let Ok(signature_bytes) = hex::decode(hex_digest) else {
        tracing::warn!("Linq webhook rejected non-hex signature header");
        return false;
    };

    let Ok(mut verifier) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    verifier.update(timestamp.as_bytes());
    verifier.update(b".");
    verifier.update(body.as_bytes());
    verifier.verify_slice(&signature_bytes).is_ok()
}

impl LinqChannel {
    /// Extract inbound user messages from a Linq Partner v3 webhook JSON envelope.
    #[must_use]
    pub fn parse_webhook_payload(&self, payload: &serde_json::Value) -> Vec<ChannelMessage> {
        let event_kind = payload
            .get("event_type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        if event_kind != INBOUND_EVENT_KIND {
            tracing::debug!(event_kind, "Linq webhook skipped non-inbound event");
            return Vec::new();
        }

        let Some(event_data) = payload.get("data") else {
            return Vec::new();
        };

        if event_data
            .get("is_from_me")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            tracing::debug!("Linq webhook skipped self-originated message");
            return Vec::new();
        }

        let Some(raw_sender) = event_data
            .get("from")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Vec::new();
        };

        let sender_e164 = normalize_e164(raw_sender);
        if !self.allows_sender(&sender_e164) {
            tracing::warn!(
                sender = %sender_e164,
                "Linq webhook dropped message from sender outside channels.linq.allowed_senders"
            );
            return Vec::new();
        }

        let Some(parts) = event_data
            .get("message")
            .and_then(|msg| msg.get("parts"))
            .and_then(serde_json::Value::as_array)
        else {
            return Vec::new();
        };

        let rendered_segments: Vec<String> = parts.iter().filter_map(render_message_part).collect();
        if rendered_segments.is_empty() {
            return Vec::new();
        }

        let joined_body = rendered_segments.join("\n").trim().to_owned();
        if joined_body.is_empty() {
            return Vec::new();
        }

        let conversation_id = event_data
            .get("chat_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let reply_target = if conversation_id.is_empty() {
            sender_e164.clone()
        } else {
            conversation_id.to_owned()
        };

        let timestamp = parse_created_at_epoch(payload.get("created_at").and_then(serde_json::Value::as_str));

        vec![ChannelMessage {
            id: Uuid::new_v4().to_string(),
            sender: sender_e164,
            reply_target,
            content: joined_body,
            channel: "linq".to_owned(),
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

    const FIXTURE_SIGNING_KEY: &str = "prx_linq_fixture_hmac_key";

    fn sign_fixture(secret: &str, ts: &str, body: &str) -> String {
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("test: valid HMAC key");
        mac.update(format!("{ts}.{body}").as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    fn allowed_adapter() -> LinqChannel {
        LinqChannel::new(
            "tok".to_owned(),
            "+15550001000".to_owned(),
            vec!["+15551234567".to_owned()],
        )
    }

    #[test]
    fn media_part_classifier_accepts_images_and_rejects_other_categories() {
        for image_mime in [
            "image/jpeg",
            "IMAGE/PNG",
            "image/heic",
            "image/avif",
            "image/webp",
            "image/tiff",
            "image/x-vendor-raw",
        ] {
            let part = json!({
                "type": "media",
                "url": "https://cdn.example.com/photo",
                "mime_type": image_mime,
            });
            assert_eq!(
                render_image_part_marker(&part),
                Some("[IMAGE:https://cdn.example.com/photo]".to_owned()),
                "expected {image_mime} to map to an IMAGE marker"
            );
        }

        for other_mime in ["audio/mpeg", "video/mp4", "application/pdf", "text/plain", ""] {
            let part = json!({
                "type": "media",
                "url": "https://cdn.example.com/blob",
                "mime_type": other_mime,
            });
            assert_eq!(
                render_image_part_marker(&part),
                None,
                "expected {other_mime} to be excluded from IMAGE markers"
            );
        }
    }

    #[test]
    fn webhook_decoder_extracts_text_and_normalizes_sender() {
        let adapter = allowed_adapter();
        let envelope = json!({
            "api_version": "v3",
            "event_type": "message.received",
            "created_at": "2026-03-10T08:30:00Z",
            "data": {
                "chat_id": "conv-42",
                "from": "15551234567",
                "is_from_me": false,
                "message": {
                    "id": "m-1",
                    "parts": [
                        { "type": "text", "value": "First line" },
                        { "type": "media", "url": "https://cdn.example.com/pic.png", "mime_type": "image/png" }
                    ]
                }
            }
        });

        let parsed = adapter.parse_webhook_payload(&envelope);
        assert_eq!(parsed.len(), 1, "expected single inbound message");
        let item = parsed.first().expect("test: first message present");
        assert_eq!(item.sender, "+15551234567", "sender must normalize to leading +");
        assert_eq!(item.reply_target, "conv-42", "chat_id must route replies");
        assert_eq!(
            item.content, "First line\n[IMAGE:https://cdn.example.com/pic.png]",
            "text and image markers must join in part order"
        );
        assert_eq!(item.channel, "linq", "channel field must be linq");
        assert_eq!(item.timestamp, 1_773_131_400, "RFC3339 timestamp must parse to seconds");
    }

    #[test]
    fn webhook_decoder_falls_back_to_sender_when_chat_id_missing() {
        let adapter = LinqChannel::new("tok".to_owned(), "+15550001000".to_owned(), vec!["*".to_owned()]);
        let envelope = json!({
            "event_type": "message.received",
            "data": {
                "from": "+15557654321",
                "is_from_me": false,
                "message": {
                    "parts": [{ "type": "text", "value": "ping" }]
                }
            }
        });

        let parsed = adapter.parse_webhook_payload(&envelope);
        let item = parsed.first().expect("test: message decoded");
        assert_eq!(
            item.reply_target, "+15557654321",
            "missing chat_id must fall back to normalized sender phone"
        );
    }

    #[test]
    fn webhook_decoder_filters_self_unauthorized_and_non_inbound_events() {
        let adapter = allowed_adapter();

        let status_event = json!({
            "event_type": "message.delivered",
            "data": { "chat_id": "c1" }
        });
        assert!(
            adapter.parse_webhook_payload(&status_event).is_empty(),
            "delivery receipts must produce no inbound turns"
        );

        let self_echo = json!({
            "event_type": "message.received",
            "data": {
                "from": "+15551234567",
                "is_from_me": true,
                "message": { "parts": [{ "type": "text", "value": "echo" }] }
            }
        });
        assert!(
            adapter.parse_webhook_payload(&self_echo).is_empty(),
            "is_from_me messages must be ignored"
        );

        let blocked_sender = json!({
            "event_type": "message.received",
            "data": {
                "from": "+15559990000",
                "is_from_me": false,
                "message": { "parts": [{ "type": "text", "value": "unlisted" }] }
            }
        });
        assert!(
            adapter.parse_webhook_payload(&blocked_sender).is_empty(),
            "unlisted sender must be filtered out"
        );

        let empty_parts = json!({
            "event_type": "message.received",
            "data": {
                "from": "+15551234567",
                "is_from_me": false,
                "message": { "parts": [{ "type": "text", "value": "   " }] }
            }
        });
        assert!(
            adapter.parse_webhook_payload(&empty_parts).is_empty(),
            "whitespace-only body must be ignored"
        );
    }

    #[test]
    fn hmac_signature_verifier_accepts_fresh_valid_digests_and_rejects_tampering() {
        let body = r#"{"event_type":"message.received"}"#;
        let fresh_ts = chrono::Utc::now().timestamp().to_string();
        let digest = sign_fixture(FIXTURE_SIGNING_KEY, &fresh_ts, body);

        assert!(
            verify_linq_signature(FIXTURE_SIGNING_KEY, body, &fresh_ts, &digest),
            "exact lowercase hex signature must verify"
        );
        assert!(
            verify_linq_signature(
                FIXTURE_SIGNING_KEY,
                body,
                &fresh_ts,
                &format!("sha256={}", digest.to_ascii_uppercase())
            ),
            "sha256= prefix and uppercase hex must verify"
        );
        assert!(
            !verify_linq_signature(FIXTURE_SIGNING_KEY, "{\"tampered\":1}", &fresh_ts, &digest),
            "modified payload body must fail HMAC verification"
        );
        assert!(
            !verify_linq_signature(FIXTURE_SIGNING_KEY, body, &fresh_ts, "not-valid-hex"),
            "malformed hex signature must fail verification"
        );
        assert!(
            !verify_linq_signature(FIXTURE_SIGNING_KEY, body, "not-a-timestamp", &digest),
            "non-numeric timestamp must fail verification"
        );

        let expired_ts = (chrono::Utc::now().timestamp() - 601).to_string();
        let expired_digest = sign_fixture(FIXTURE_SIGNING_KEY, &expired_ts, body);
        assert!(
            !verify_linq_signature(FIXTURE_SIGNING_KEY, body, &expired_ts, &expired_digest),
            "timestamps older than 300 seconds must fail replay protection"
        );
    }
}
