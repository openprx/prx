//! Binary `pbbp2` protobuf `WebSocket` frame codec, fragment collector, and text/post normalizers.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use prost::Message as ProstMessage;
use tokio_tungstenite::tungstenite::Message as WsFrame;

/// Maximum multi-frame fragments accepted for a single `Lark` `WebSocket` event.
const MAX_ALLOWED_FRAGMENTS: usize = 128;

/// Maximum lifetime of an incomplete multi-frame fragment entry before eviction.
const FRAGMENT_EXPIRY: Duration = Duration::from_mins(5);

/// Key/value metadata header inside a `Feishu`/`Lark` `pbbp2` binary `WebSocket` packet.
#[derive(Clone, PartialEq, ProstMessage)]
pub(super) struct FrameMetaHeader {
    #[prost(string, tag = "1")]
    pub(super) name: String,
    #[prost(string, tag = "2")]
    pub(super) val: String,
}

/// Binary `Feishu`/`Lark` `WebSocket` packet (`pbbp2` wire schema).
///
/// `frame_kind == 0` represents control frames (`ping` / `pong`);
/// `frame_kind == 1` represents data/event frames.
#[derive(Clone, PartialEq, ProstMessage)]
pub(super) struct BinaryWsPacket {
    #[prost(uint64, tag = "1")]
    pub(super) sequence: u64,
    #[prost(uint64, tag = "2")]
    pub(super) trace_id: u64,
    #[prost(int32, tag = "3")]
    pub(super) service_id: i32,
    #[prost(int32, tag = "4")]
    pub(super) frame_kind: i32,
    #[prost(message, repeated, tag = "5")]
    pub(super) headers: Vec<FrameMetaHeader>,
    #[prost(bytes = "vec", optional, tag = "8")]
    pub(super) body: Option<Vec<u8>>,
}

impl BinaryWsPacket {
    /// Constructs a control `ping` frame for `service_id`.
    pub(super) fn new_ping(sequence: u64, service_id: i32) -> Self {
        Self {
            sequence,
            trace_id: 0,
            service_id,
            frame_kind: 0,
            headers: vec![FrameMetaHeader {
                name: "type".to_string(),
                val: "ping".to_string(),
            }],
            body: None,
        }
    }

    /// Returns `true` when this packet is a control frame (`frame_kind == 0`).
    pub(super) const fn is_control(&self) -> bool {
        self.frame_kind == 0
    }

    /// Looks up a metadata header value by key, returning `""` when absent.
    pub(super) fn header_str<'a>(&'a self, target_key: &str) -> &'a str {
        self.headers
            .iter()
            .find(|entry| entry.name == target_key)
            .map_or("", |entry| entry.val.as_str())
    }

    /// Converts an inbound data frame into its `200 OK` binary acknowledgement payload.
    pub(super) fn into_ack_bytes(mut self) -> Vec<u8> {
        self.body = Some(br#"{"code":200,"headers":{},"data":[]}"#.to_vec());
        self.headers.push(FrameMetaHeader {
            name: "biz_rt".to_string(),
            val: "0".to_string(),
        });
        self.encode_to_vec()
    }
}

/// Reassembles multi-part `Feishu`/`Lark` data frames keyed by `message_id`.
#[derive(Default)]
pub(super) struct FragmentCollector {
    inflight: HashMap<String, (Vec<Option<Vec<u8>>>, Instant)>,
}

impl FragmentCollector {
    /// Evicts incomplete fragment buffers older than [`FRAGMENT_EXPIRY`].
    pub(super) fn purge_expired(&mut self, now: Instant) {
        self.inflight
            .retain(|_, (_, started_at)| now.saturating_duration_since(*started_at) < FRAGMENT_EXPIRY);
    }

    /// Accepts one data frame and returns the complete payload once all parts have arrived.
    pub(super) fn ingest(&mut self, packet: &BinaryWsPacket) -> Option<Vec<u8>> {
        let message_id = packet.header_str("message_id");
        let total_parts = packet.header_str("sum").parse::<usize>().unwrap_or(1).max(1);
        let part_index = packet.header_str("seq").parse::<usize>().unwrap_or(0);

        if total_parts == 1 || message_id.is_empty() || part_index >= total_parts {
            return Some(packet.body.clone().unwrap_or_default());
        }
        if total_parts > MAX_ALLOWED_FRAGMENTS {
            tracing::warn!(
                total_parts,
                "Lark: fragment count exceeds limit; processing frame payload standalone"
            );
            return Some(packet.body.clone().unwrap_or_default());
        }

        let bucket = self
            .inflight
            .entry(message_id.to_string())
            .or_insert_with(|| (vec![None; total_parts], Instant::now()));
        if bucket.0.len() != total_parts {
            *bucket = (vec![None; total_parts], Instant::now());
        }
        if let Some(slot) = bucket.0.get_mut(part_index) {
            *slot = packet.body.clone();
        }

        if !bucket.0.iter().all(Option::is_some) {
            return None;
        }

        let combined: Vec<u8> = bucket
            .0
            .iter()
            .filter_map(|part| part.as_deref())
            .flatten()
            .copied()
            .collect();
        self.inflight.remove(message_id);
        Some(combined)
    }
}

/// Returns `true` for `WebSocket` frames that prove upstream liveness (`Binary`, `Ping`, `Pong`).
pub(super) const fn is_live_ws_frame(frame: &WsFrame) -> bool {
    matches!(frame, WsFrame::Binary(_) | WsFrame::Ping(_) | WsFrame::Pong(_))
}

/// Parses `service_id` from a `Feishu`/`Lark` `WebSocket` endpoint query string.
pub(super) fn extract_service_id_from_query(endpoint_url: &str) -> i32 {
    let Some((_, query)) = endpoint_url.split_once('?') else {
        return 0;
    };
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("service_id=")
            && let Ok(parsed) = val.parse::<i32>()
        {
            return parsed;
        }
    }
    0
}

/// Formats only the origin (`scheme://host[:port]`) of a `WebSocket` URL so capability tickets never enter logs.
pub(super) fn ws_target_label(raw_url: &str) -> String {
    let Ok(parsed) = reqwest::Url::parse(raw_url) else {
        return "<unparsable url>".to_string();
    };
    let Some(host) = parsed.host() else {
        return "<unparsable url>".to_string();
    };
    parsed.port().map_or_else(
        || format!("{}://{host}", parsed.scheme()),
        |port| format!("{}://{host}:{port}", parsed.scheme()),
    )
}

/// Extracts plain text from a `Lark` `"text"` or `"post"` message `content` JSON string.
pub(super) fn decode_lark_message_body(message_type: &str, raw_content: &str) -> Option<String> {
    match message_type {
        "text" => {
            let parsed = serde_json::from_str::<serde_json::Value>(raw_content).ok()?;
            parsed
                .get("text")
                .and_then(serde_json::Value::as_str)
                .filter(|txt| !txt.is_empty())
                .map(str::to_string)
        }
        "post" => flatten_rich_post_json(raw_content),
        other => {
            tracing::debug!(message_type = %other, "Lark: ignoring unsupported message_type");
            None
        }
    }
}

/// Flattens a `Feishu`/`Lark` rich-text `post` JSON document into plain text.
pub(super) fn flatten_rich_post_json(raw_content: &str) -> Option<String> {
    let root = serde_json::from_str::<serde_json::Value>(raw_content).ok()?;
    let localized = if root.get("content").is_some() {
        &root
    } else {
        root.get("zh_cn")
            .or_else(|| root.get("en_us"))
            .or_else(|| root.as_object().and_then(|map| map.values().find(|v| v.is_object())))?
    };

    let mut buffer = String::new();
    if let Some(heading) = localized
        .get("title")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        buffer.push_str(heading);
        buffer.push_str("\n\n");
    }

    if let Some(blocks) = localized.get("content").and_then(serde_json::Value::as_array) {
        for paragraph in blocks {
            let Some(nodes) = paragraph.as_array() else {
                continue;
            };
            for node in nodes {
                append_rich_post_node(node, &mut buffer);
            }
            buffer.push('\n');
        }
    }

    let trimmed = buffer.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn append_rich_post_node(node: &serde_json::Value, out: &mut String) {
    match node.get("tag").and_then(serde_json::Value::as_str).unwrap_or("") {
        "text" => {
            if let Some(span) = node.get("text").and_then(serde_json::Value::as_str) {
                out.push_str(span);
            }
        }
        "a" => {
            let label = node
                .get("text")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| node.get("href").and_then(serde_json::Value::as_str))
                .unwrap_or("");
            out.push_str(label);
        }
        "at" => {
            let target = node
                .get("user_name")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| node.get("user_id").and_then(serde_json::Value::as_str))
                .unwrap_or("user");
            out.push('@');
            out.push_str(target);
        }
        _ => {}
    }
}

/// Removes `@_user_<digits>` mention placeholders injected by `Feishu`/`Lark` in group messages.
pub(super) fn remove_feishu_mention_tokens(text: &str) -> String {
    const PREFIX: &str = "@_user_";
    let mut cleaned = String::with_capacity(text.len());
    let mut cursor = 0usize;

    while let Some(tail) = text.get(cursor..) {
        if tail.is_empty() {
            break;
        }
        if let Some(after_prefix) = tail.strip_prefix(PREFIX) {
            let digit_bytes = after_prefix.bytes().take_while(u8::is_ascii_digit).count();
            if digit_bytes > 0 {
                cursor += PREFIX.len() + digit_bytes;
                if text.get(cursor..).is_some_and(|rest| rest.starts_with(' ')) {
                    cursor += 1;
                }
                continue;
            }
        }

        let Some(ch) = tail.chars().next() else {
            break;
        };
        cleaned.push(ch);
        cursor += ch.len_utf8();
    }

    cleaned
}
