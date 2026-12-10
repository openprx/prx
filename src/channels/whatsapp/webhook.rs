//! Meta Graph Cloud API webhook payload parser and sender normalization.

use super::WHATSAPP_CHANNEL_NAME;
use crate::channels::traits::{ChannelMessage, ChatKind};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Normalize a raw Meta `"from"` phone identifier into canonical `+`-prefixed form.
pub(super) fn normalize_e164_sender(raw_sender: &str) -> String {
    let trimmed = raw_sender.trim();
    if trimmed.starts_with('+') {
        trimmed.to_owned()
    } else {
        format!("+{trimmed}")
    }
}

/// Check whether `normalized_e164` is permitted by `allowed_numbers`.
///
/// An empty allowlist denies all callers; `"*"` permits every caller; any other
/// entry must match `normalized_e164` verbatim.
pub(super) fn sender_matches_allowlist(normalized_e164: &str, allowed_numbers: &[String]) -> bool {
    allowed_numbers
        .iter()
        .any(|rule| rule == "*" || rule == normalized_e164)
}

fn current_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn resolve_message_timestamp(message_node: &Value) -> u64 {
    message_node
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|digits| digits.parse::<u64>().ok())
        .unwrap_or_else(current_unix_seconds)
}

/// Extract inbound text messages from a Meta Cloud API webhook JSON document.
pub(super) fn extract_inbound_messages(payload: &Value, allowed_numbers: &[String]) -> Vec<ChannelMessage> {
    let Some(entries) = payload.get("entry").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut accepted = Vec::new();

    for entry_node in entries {
        let Some(change_list) = entry_node.get("changes").and_then(Value::as_array) else {
            continue;
        };

        for change_node in change_list {
            let Some(message_list) = change_node
                .get("value")
                .and_then(|val| val.get("messages"))
                .and_then(Value::as_array)
            else {
                continue;
            };

            for item in message_list {
                if let Some(parsed) = decode_single_inbound_item(item, allowed_numbers) {
                    accepted.push(parsed);
                }
            }
        }
    }

    accepted
}

fn decode_single_inbound_item(item: &Value, allowed_numbers: &[String]) -> Option<ChannelMessage> {
    let raw_sender = item.get("from").and_then(Value::as_str)?;
    if raw_sender.is_empty() {
        return None;
    }

    let sender_e164 = normalize_e164_sender(raw_sender);
    if !sender_matches_allowlist(&sender_e164, allowed_numbers) {
        tracing::warn!(
            sender = %sender_e164,
            "WhatsApp Cloud API webhook ignored message from sender outside channels_config.whatsapp.allowed_numbers"
        );
        return None;
    }

    let Some(text_node) = item.get("text") else {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("unknown");
        tracing::debug!(
            message_type = %kind,
            "WhatsApp Cloud API webhook skipped non-text event"
        );
        return None;
    };

    let body = text_node.get("body").and_then(Value::as_str).unwrap_or("");
    if body.is_empty() {
        return None;
    }

    let timestamp = resolve_message_timestamp(item);

    Some(ChannelMessage {
        id: Uuid::new_v4().to_string(),
        reply_target: sender_e164.clone(),
        sender: sender_e164,
        content: body.to_owned(),
        channel: WHATSAPP_CHANNEL_NAME.to_owned(),
        timestamp,
        thread_ts: None,
        chat_kind: ChatKind::Dm,
        chat_title: None,
        sender_display: None,
        mentioned_uuids: Vec::new(),
        mentioned: false,
        is_group_hint: false,
        sender_is_bot: false,
    })
}
