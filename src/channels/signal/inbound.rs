//! `Signal` inbound envelope processing, attachment admission, `SSE` streaming, and `REST` polling.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use tokio::sync::mpsc;

use super::client::{GROUP_ROUTE_PREFIX, SignalChannel};
use super::documents::{attachment_max_bytes, extract_document_text};
use super::storm_guard::UserEventGuardDecision;
use super::wire::{DataMessage, Envelope, GroupInfo, SseEnvelope};
use crate::channels::activity::LivenessModel;
use crate::channels::traits::{Channel, ChannelMessage, ChatKind};
use crate::config::MediaConfig;
use crate::media::{ManagedArtifact, MediaArtifactOwner, MediaCategory, MediaProcessingOutcome, TypeHint};
use crate::providers::utf8_stream::Utf8StreamDecoder;

/// Maximum deduplication window (seconds) applied to direct-message user turns.
const DIRECT_MSG_DEDUPE_CAP_SECS: u64 = 5;

/// Extra margin (seconds) added to worst-case `REST` poll backoff for liveness reporting.
const POLL_LIVENESS_SLACK_SECS: u64 = 15;

/// Maximum characters of extracted document text inlined into message content.
const MAX_INLINE_DOC_BYTES: usize = 8_000;

impl SignalChannel {
    /// Resolves the effective sender identifier, preferring `sourceNumber` (`E.164`) over `source`.
    pub(super) fn sender(envelope: &Envelope) -> Option<String> {
        envelope
            .source_number
            .as_deref()
            .or(envelope.source.as_deref())
            .map(str::to_string)
    }

    /// Returns `true` when `sender` is authorized by `allowed_from` (`"*"` permits any sender).
    pub(super) fn is_sender_allowed(&self, sender: &str) -> bool {
        self.allowed_from.iter().any(|entry| entry == "*" || entry == sender)
    }

    /// Returns `true` when `data_msg` matches the configured `group_id` filter (`"dm"` restricts to DMs).
    pub(super) fn matches_group(&self, data_msg: &DataMessage) -> bool {
        let Some(configured_group) = self.group_id.as_deref() else {
            return true;
        };
        data_msg
            .group_info
            .as_ref()
            .and_then(|info| info.group_id.as_deref())
            .map_or_else(
                || configured_group.eq_ignore_ascii_case("dm"),
                |gid| gid == configured_group,
            )
    }

    /// Builds the reply routing target (`group:<id>` for group chats, `sender` for 1:1 chats).
    pub(super) fn reply_target(&self, data_msg: &DataMessage, sender: &str) -> String {
        data_msg
            .group_info
            .as_ref()
            .and_then(|info| info.group_id.as_deref())
            .map_or_else(|| sender.to_string(), |gid| format!("{GROUP_ROUTE_PREFIX}{gid}"))
    }

    fn coerce_u64(val: &serde_json::Value) -> Option<u64> {
        val.as_u64()
            .or_else(|| val.as_i64().and_then(|n| u64::try_from(n).ok()))
            .or_else(|| val.as_str().and_then(|s| s.parse::<u64>().ok()))
    }

    fn coerce_bool(val: &serde_json::Value) -> Option<bool> {
        if let Some(flag) = val.as_bool() {
            return Some(flag);
        }
        match val.as_str()?.trim() {
            s if s.eq_ignore_ascii_case("true") => Some(true),
            s if s.eq_ignore_ascii_case("false") => Some(false),
            _ => None,
        }
    }

    fn coerce_string(val: &serde_json::Value) -> Option<String> {
        val.as_str()
            .map(str::to_string)
            .or_else(|| val.as_u64().map(|n| n.to_string()))
            .or_else(|| val.as_i64().map(|n| n.to_string()))
    }

    pub(super) fn json_u64(obj: &serde_json::Value, keys: &[&str]) -> Option<u64> {
        keys.iter().filter_map(|k| obj.get(*k)).find_map(Self::coerce_u64)
    }

    pub(super) fn json_bool(obj: &serde_json::Value, keys: &[&str]) -> Option<bool> {
        keys.iter().filter_map(|k| obj.get(*k)).find_map(Self::coerce_bool)
    }

    pub(super) fn json_string(obj: &serde_json::Value, keys: &[&str]) -> Option<String> {
        keys.iter()
            .filter_map(|k| obj.get(*k))
            .find_map(Self::coerce_string)
            .filter(|s| !s.trim().is_empty())
    }

    pub(super) fn story_reply_payload(data_msg: &DataMessage) -> Option<(&serde_json::Value, &'static str)> {
        if let Some(reply) = data_msg.story_reply.as_ref() {
            return Some((reply, "storyReply"));
        }
        data_msg.story_context.as_ref().map(|ctx| (ctx, "storyContext"))
    }

    fn contains_story_content(envelope: &Envelope, data_msg: Option<&DataMessage>) -> bool {
        envelope.story_message.is_some() || data_msg.and_then(Self::story_reply_payload).is_some()
    }

    pub(super) fn contact_payloads(data_msg: &DataMessage) -> Vec<&serde_json::Value> {
        let mut items = Vec::new();
        if let Some(contacts) = data_msg.contacts.as_ref() {
            if let Some(arr) = contacts.as_array() {
                items.extend(arr.iter());
            } else {
                items.push(contacts);
            }
        }
        if let Some(contact_msg) = data_msg.contact_message.as_ref() {
            if let Some(arr) = contact_msg.as_array() {
                items.extend(arr.iter());
            } else if let Some(nested) = contact_msg.get("contacts").and_then(serde_json::Value::as_array) {
                items.extend(nested.iter());
            } else {
                items.push(contact_msg);
            }
        }
        items
    }

    pub(super) fn collect_contact_number_fragments(
        node: &serde_json::Value,
        under_phone_field: bool,
        collected: &mut Vec<String>,
    ) {
        match node {
            serde_json::Value::String(raw) if under_phone_field => {
                let digits_only: String = raw.chars().filter(char::is_ascii_digit).collect();
                if digits_only.len() >= 4
                    && let Some(tail) = digits_only.get(digits_only.len().saturating_sub(4)..)
                    && !tail.is_empty()
                    && collected.len() < 8
                    && !collected.iter().any(|existing| existing == tail)
                {
                    collected.push(tail.to_string());
                }
            }
            serde_json::Value::Array(elements) => {
                for element in elements {
                    Self::collect_contact_number_fragments(element, under_phone_field, collected);
                }
            }
            serde_json::Value::Object(entries) => {
                for (field_name, child) in entries {
                    let lower = field_name.to_ascii_lowercase();
                    let is_phone_key = under_phone_field
                        || lower.contains("number")
                        || lower.contains("phone")
                        || lower == "e164"
                        || lower == "value";
                    Self::collect_contact_number_fragments(child, is_phone_key, collected);
                }
            }
            _ => {}
        }
    }

    pub(super) fn sync_group_update_meta(
        sync_payload: &serde_json::Value,
    ) -> Option<serde_json::Map<String, serde_json::Value>> {
        let target_map = locate_sync_group_map(sync_payload)?;
        extract_group_update_map(target_map)
    }

    fn extract_sync_group_id(sync_payload: &serde_json::Value) -> Option<String> {
        Self::sync_group_update_meta(sync_payload)?
            .get("group_id")?
            .as_str()
            .map(str::to_string)
    }

    pub(super) fn group_info_update_meta(info: &GroupInfo) -> Option<serde_json::Map<String, serde_json::Value>> {
        let carries_mutation = info.r#type.is_some()
            || info.members.is_some()
            || info.title.is_some()
            || info.members_added.is_some()
            || info.members_removed.is_some();
        if !carries_mutation {
            return None;
        }

        let mut meta = serde_json::Map::new();
        meta.insert("type".into(), serde_json::Value::String("groupUpdate".into()));
        meta.insert(
            "group_id".into(),
            serde_json::Value::String(info.group_id.clone().unwrap_or_else(|| "unknown".to_string())),
        );
        meta.insert(
            "update_type".into(),
            serde_json::Value::String(info.r#type.clone().unwrap_or_else(|| "groupInfo".to_string())),
        );

        insert_optional_array_len(&mut meta, "member_count", info.members.as_deref());
        insert_optional_array_len(&mut meta, "members_added", info.members_added.as_deref());
        insert_optional_array_len(&mut meta, "members_removed", info.members_removed.as_deref());

        if let Some(group_title) = info
            .title
            .as_deref()
            .or(info.group_name.as_deref())
            .filter(|t| !t.trim().is_empty())
        {
            meta.insert("title".into(), serde_json::Value::String(group_title.to_string()));
            meta.insert("title_changed".into(), serde_json::Value::Bool(true));
        }

        Some(meta)
    }

    pub(super) fn guard_allow_user_event(
        &self,
        key: &str,
        fingerprint: &str,
        now: Instant,
        is_group_message: bool,
    ) -> UserEventGuardDecision {
        let mut guard = self.storm_guard.lock();
        if guard.is_breaker_open(key, now) {
            return UserEventGuardDecision::BreakerOpen;
        }

        let effective_ttl = if is_group_message {
            guard.settings.dedupe_ttl
        } else {
            guard
                .settings
                .dedupe_ttl
                .min(Duration::from_secs(DIRECT_MSG_DEDUPE_CAP_SECS))
        };

        if guard.is_duplicate(fingerprint, effective_ttl, now) {
            return UserEventGuardDecision::Duplicate;
        }
        if is_group_message && guard.within_min_reply_interval(key, now) {
            return UserEventGuardDecision::MinReplyInterval;
        }

        guard.record_user_pass(key, fingerprint, now, is_group_message);
        UserEventGuardDecision::Allowed
    }

    /// Evaluates an inbound `Signal` [`Envelope`] against allowlists, group filters, and storm protection.
    pub(super) fn process_envelope(&self, envelope: &Envelope) -> Option<ChannelMessage> {
        let embedded_edit = envelope
            .edit_message
            .as_ref()
            .and_then(|edit| edit.get("dataMessage"))
            .and_then(|dm| serde_json::from_value::<DataMessage>(dm.clone()).ok());
        let data_msg = envelope.data_message.as_ref().or(embedded_edit.as_ref());

        if self.ignore_stories && Self::contains_story_content(envelope, data_msg) {
            return None;
        }

        let sender = Self::sender(envelope)?;
        let sync_gid = envelope.sync_message.as_ref().and_then(Self::extract_sync_group_id);
        let is_group_chat = data_msg.and_then(|dm| dm.group_info.as_ref()).is_some() || sync_gid.is_some();

        if !self.is_sender_allowed(&sender) && (!is_group_chat || !self.allowed_from.is_empty()) {
            return None;
        }

        if let Some(dm) = data_msg {
            if !self.matches_group(dm) {
                return None;
            }
        } else if let Some(configured_gid) = self.group_id.as_deref()
            && !configured_gid.eq_ignore_ascii_case("dm")
            && sync_gid.as_deref() != Some(configured_gid)
        {
            return None;
        }

        let reply_route = data_msg
            .map(|dm| self.reply_target(dm, &sender))
            .or_else(|| sync_gid.as_deref().map(|gid| format!("{GROUP_ROUTE_PREFIX}{gid}")))
            .unwrap_or_else(|| sender.clone());
        let guard_key = format!("signal:{reply_route}");

        let prefixes = Self::build_event_prefixes(envelope, data_msg);
        let carries_attachments = data_msg
            .and_then(|dm| dm.attachments.as_ref())
            .is_some_and(|list| !list.is_empty());
        let body_text = data_msg.and_then(|dm| dm.message.as_deref()).unwrap_or("");

        if self.ignore_attachments && carries_attachments && body_text.is_empty() && prefixes.is_empty() {
            return None;
        }

        let now = Instant::now();
        if self.storm_guard.lock().is_breaker_open(&guard_key, now) {
            tracing::warn!(key = %guard_key, "Signal storm guard: breaker open, dropping envelope");
            return None;
        }

        let has_ephemeral_signal = envelope.typing_message.is_some() || envelope.receipt_message.is_some();
        let has_substantive_event = prefixes
            .iter()
            .any(|line| !line.contains(r#""type":"typingMessage""#) && !line.contains(r#""type":"receiptMessage""#));
        let only_ephemeral = body_text.is_empty()
            && !carries_attachments
            && ((has_ephemeral_signal && !has_substantive_event) || prefixes.is_empty());

        if only_ephemeral {
            if self.storm_guard.lock().record_non_user_event(&guard_key, now) {
                tracing::warn!(key = %guard_key, "Signal storm guard: abnormal non-user rate tripped breaker");
            }
            return None;
        }

        let fingerprint = compute_turn_fingerprint(&sender, body_text, &prefixes, carries_attachments);
        match self.guard_allow_user_event(&guard_key, &fingerprint, now, is_group_chat) {
            UserEventGuardDecision::Allowed => {}
            decision => {
                tracing::warn!(
                    key = %guard_key,
                    ?decision,
                    "Signal storm guard rejected user event"
                );
                return None;
            }
        }

        let msg_ts_ms = data_msg
            .and_then(|dm| dm.timestamp)
            .or(envelope.timestamp)
            .unwrap_or_else(current_unix_millis);

        let group_info = data_msg.and_then(|dm| dm.group_info.as_ref());
        let group_display = group_info
            .and_then(|g| {
                g.group_name
                    .as_deref()
                    .filter(|n| !n.trim().is_empty())
                    .or(g.group_id.as_deref())
            })
            .or(sync_gid.as_deref());

        let quoted_body = data_msg
            .and_then(|dm| dm.quote.as_ref())
            .and_then(|q| Self::json_string(q, &["text", "message", "body"]));

        let formatted_body = assemble_signal_message_content(
            is_group_chat,
            group_info.and_then(|g| g.group_name.as_deref()),
            group_display,
            &sender,
            msg_ts_ms,
            &prefixes,
            body_text,
            quoted_body.as_deref(),
        );

        Some(ChannelMessage {
            id: format!("sig_{msg_ts_ms}"),
            sender,
            reply_target: reply_route,
            content: formatted_body,
            channel: "signal".to_string(),
            timestamp: msg_ts_ms / 1_000,
            chat_kind: if is_group_chat { ChatKind::Group } else { ChatKind::Dm },
            chat_title: group_display.map(str::to_string),
            sender_display: None,
            thread_ts: None,
            mentioned_uuids: collect_mentioned_identifiers(data_msg),
            mentioned: false,
            is_group_hint: false,
            sender_is_bot: false,
        })
    }

    /// Admits one `Signal` attachment into the workspace [`MediaArtifactOwner`] and formats its inline marker.
    pub(super) async fn download_attachment_as_marker(&self, att: &serde_json::Value) -> Option<String> {
        let declared_mime = att
            .get("contentType")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("application/octet-stream");
        let declared_name = att
            .get("filename")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("attachment");
        let att_id = att.get("id").and_then(Self::coerce_string);

        if self.is_native {
            return self
                .import_native_attachment(att, att_id.as_deref(), declared_mime, declared_name)
                .await;
        }
        let id = att_id?;
        self.import_rest_attachment(&id, declared_mime, declared_name).await
    }

    async fn import_native_attachment(
        &self,
        att: &serde_json::Value,
        att_id: Option<&str>,
        declared_mime: &str,
        declared_name: &str,
    ) -> Option<String> {
        let local_path_str = att
            .get("file")
            .or_else(|| att.get("storedFilename"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                let root = self.data_dir.as_deref()?;
                let id = att_id?;
                Some(format!("{root}/attachments/{id}"))
            })?;

        let disk_path = PathBuf::from(&local_path_str);
        if !disk_path.exists() {
            tracing::warn!(path = %local_path_str, "Signal native: attachment file missing on disk");
            return None;
        }

        let Some(owner) = self.artifact_owner.as_ref() else {
            tracing::error!("Signal attachment rejected: workspace MediaArtifactOwner not configured");
            return None;
        };

        let type_hint = TypeHint::new().with_mime(declared_mime).with_file_name(declared_name);
        let size_cap = attachment_max_bytes(declared_mime, &self.media_config);
        let artifact = match owner.import_channel_file(&disk_path, &type_hint, size_cap).await {
            Ok(admitted) => admitted,
            Err(err) => {
                tracing::warn!(
                    path = %disk_path.display(),
                    error = %err,
                    "Signal native: attachment rejected during admission"
                );
                return None;
            }
        };

        render_artifact_marker(&artifact, declared_name, &self.media_config, owner.as_ref()).await
    }

    async fn import_rest_attachment(
        &self,
        attachment_id: &str,
        declared_mime: &str,
        declared_name: &str,
    ) -> Option<String> {
        let download_url = format!("{}/v1/attachments/{attachment_id}", self.http_url);
        let response = self
            .build_http_client()
            .get(download_url)
            .timeout(Duration::from_mins(1))
            .send()
            .await
            .ok()?;

        if !response.status().is_success() {
            tracing::warn!(
                attachment_id = %attachment_id,
                status = %response.status(),
                "Signal REST: attachment download failed"
            );
            return None;
        }

        let Some(owner) = self.artifact_owner.as_ref() else {
            tracing::error!("Signal attachment rejected: workspace MediaArtifactOwner not configured");
            return None;
        };

        let type_hint = TypeHint::new().with_mime(declared_mime).with_file_name(declared_name);
        let size_cap = attachment_max_bytes(declared_mime, &self.media_config);
        let label = format!("Signal attachment {attachment_id}");
        let artifact = match owner
            .import_channel_response(response, &label, &type_hint, size_cap)
            .await
        {
            Ok(admitted) => admitted,
            Err(err) => {
                tracing::warn!(
                    attachment_id = %attachment_id,
                    error = %err,
                    "Signal REST: attachment rejected during admission"
                );
                return None;
            }
        };

        render_artifact_marker(&artifact, declared_name, &self.media_config, owner.as_ref()).await
    }

    async fn attach_media_markers(&self, mut message: ChannelMessage, envelope: &Envelope) -> ChannelMessage {
        if self.ignore_attachments {
            return message;
        }
        let Some(raw_list) = envelope
            .data_message
            .as_ref()
            .and_then(|dm| dm.attachments.as_ref())
            .filter(|list| !list.is_empty())
        else {
            return message;
        };

        let declared_images = raw_list
            .iter()
            .filter(|item| {
                item.get("contentType")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|ct| ct.starts_with("image/"))
            })
            .count();

        let mut resolved_images = 0usize;
        for item in raw_list {
            if let Some(marker) = self.download_attachment_as_marker(item).await {
                message.content.push('\n');
                message.content.push_str(&marker);
                if marker.starts_with("[IMAGE:") {
                    resolved_images += 1;
                }
            }
        }

        let total_images = declared_images.max(resolved_images);
        if total_images > 0 {
            message.content.push('\n');
            message.content.push_str(&format!(
                "[signal-meta image_attachments={total_images} resolved_image_markers={resolved_images} vision_required=true]"
            ));
        }

        message
    }

    /// Long-running `REST` polling receive loop for `signal-cli-rest-api` (`/v1/receive/{account}`).
    pub(super) async fn listen_polling(
        &self,
        poll_endpoint: &str,
        tx: mpsc::Sender<ChannelMessage>,
    ) -> anyhow::Result<()> {
        let cadence = Duration::from_secs(2);
        let max_backoff_secs = 60u64;
        let mut backoff_secs = 2u64;

        crate::channels::activity::register(
            self.name(),
            LivenessModel::Bounded(cadence + Duration::from_secs(max_backoff_secs + POLL_LIVENESS_SLACK_SECS)),
        );

        loop {
            let outcome = self
                .build_http_client()
                .get(poll_endpoint)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .map_err(reqwest::Error::without_url);

            match outcome {
                Ok(resp) if resp.status().is_success() => {
                    backoff_secs = 2;
                    crate::channels::activity::record_upstream(self.name());
                    let body = resp.text().await.unwrap_or_default();
                    if !body.is_empty()
                        && body != "[]"
                        && let Ok(batch) = serde_json::from_str::<Vec<SseEnvelope>>(&body)
                    {
                        for item in &batch {
                            if let Some(env) = item.envelope.as_ref()
                                && let Some(msg) = self.process_envelope(env)
                            {
                                let enriched = self.attach_media_markers(msg, env).await;
                                if tx.send(enriched).await.is_err() {
                                    return Ok(());
                                }
                            }
                        }
                    }
                }
                Ok(resp) => {
                    tracing::warn!(
                        status = %resp.status(),
                        "Signal REST poll returned non-success status; backing off"
                    );
                    tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(max_backoff_secs);
                }
                Err(err) => {
                    tracing::warn!("Signal REST poll transport error ({err}); backing off");
                    tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(max_backoff_secs);
                }
            }

            tokio::time::sleep(cadence).await;
        }
    }

    /// Long-running `SSE` receive loop for `signal-cli` (`/api/v1/events`).
    pub(super) async fn listen_sse(
        &self,
        stream_endpoint: &str,
        tx: mpsc::Sender<ChannelMessage>,
    ) -> anyhow::Result<()> {
        let parsed_url = reqwest::Url::parse(stream_endpoint)?;
        crate::channels::activity::register(self.name(), LivenessModel::Passive);

        let max_backoff_secs = 60u64;
        let mut backoff_secs = 2u64;

        loop {
            let connect_res = self
                .build_http_client()
                .get(parsed_url.clone())
                .header("Accept", "text/event-stream")
                .send()
                .await
                .map_err(reqwest::Error::without_url);

            let response = match connect_res {
                Ok(resp) if resp.status().is_success() => resp,
                Ok(resp) => {
                    let status = resp.status();
                    let detail = resp.text().await.unwrap_or_default();
                    tracing::warn!(status = %status, "Signal SSE connection rejected: {detail}");
                    tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(max_backoff_secs);
                    continue;
                }
                Err(err) => {
                    tracing::warn!("Signal SSE connection failed ({err}); retrying");
                    tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(max_backoff_secs);
                    continue;
                }
            };

            backoff_secs = 2;
            if !self.consume_sse_response(response, &tx).await {
                return Ok(());
            }

            tracing::debug!("Signal SSE stream disconnected; reconnecting after brief delay");
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    /// Streams and decodes a single `SSE` response body. Returns `false` only if `tx` closed.
    async fn consume_sse_response(&self, response: reqwest::Response, tx: &mpsc::Sender<ChannelMessage>) -> bool {
        let mut byte_chunks = response.bytes_stream();
        let mut line_buffer = String::new();
        let mut active_event_data = String::new();
        let mut utf8_decoder = Utf8StreamDecoder::new();

        while let Some(next_chunk) = byte_chunks.next().await {
            let Ok(bytes) = next_chunk else {
                break;
            };

            let replacement_count = utf8_decoder.push_lossy(&bytes, &mut line_buffer);
            if replacement_count > 0 {
                tracing::warn!(
                    replacements = replacement_count,
                    "Signal SSE stream contained {replacement_count} malformed byte sequence(s); substituted U+FFFD"
                );
            }

            crate::channels::activity::record_upstream(self.name());

            while let Some((raw_line, rest)) = line_buffer.split_once('\n') {
                let clean_line = raw_line.trim_end_matches('\r').to_string();
                let remaining = rest.to_string();
                line_buffer = remaining;

                if clean_line.starts_with(':') {
                    continue;
                }
                if clean_line.is_empty() {
                    if !active_event_data.is_empty() {
                        let keep_running = self.dispatch_sse_json(&active_event_data, tx).await;
                        active_event_data.clear();
                        if !keep_running {
                            return false;
                        }
                    }
                } else if let Some(payload_line) = clean_line.strip_prefix("data:") {
                    if !active_event_data.is_empty() {
                        active_event_data.push('\n');
                    }
                    active_event_data.push_str(payload_line.trim_start());
                }
            }
        }

        if let Err(incomplete_err) = utf8_decoder.finish() {
            tracing::warn!(
                "Signal SSE stream ended mid-character; trailing partial UTF-8 bytes lost: {incomplete_err}"
            );
        }

        if !active_event_data.is_empty() && !self.dispatch_sse_json(&active_event_data, tx).await {
            return false;
        }
        true
    }

    async fn dispatch_sse_json(&self, raw_json: &str, tx: &mpsc::Sender<ChannelMessage>) -> bool {
        let Ok(parsed) = serde_json::from_str::<SseEnvelope>(raw_json) else {
            return true;
        };
        let Some(envelope) = parsed.envelope.as_ref() else {
            return true;
        };
        let Some(msg) = self.process_envelope(envelope) else {
            return true;
        };
        let enriched = self.attach_media_markers(msg, envelope).await;
        tx.send(enriched).await.is_ok()
    }
}

fn insert_optional_array_len(
    target: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    items: Option<&[serde_json::Value]>,
) {
    if let Some(count) = items.and_then(|slice| u64::try_from(slice.len()).ok()) {
        target.insert(key.to_string(), serde_json::Value::Number(count.into()));
    }
}

fn read_map_group_id(map: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    let raw = map.get("groupId").or_else(|| map.get("group_id"))?;
    let val = raw
        .as_str()
        .map(str::to_string)
        .or_else(|| raw.as_u64().map(|n| n.to_string()))
        .or_else(|| raw.as_i64().map(|n| n.to_string()))?;
    if val.trim().is_empty() { None } else { Some(val) }
}

fn has_group_mutation_keys(map: &serde_json::Map<String, serde_json::Value>) -> bool {
    const MUTATION_KEYS: &[&str] = &[
        "type",
        "updateType",
        "changeType",
        "title",
        "groupTitle",
        "groupName",
        "name",
        "members",
        "membersAdded",
        "membersRemoved",
        "memberCount",
        "revision",
    ];
    MUTATION_KEYS.iter().any(|k| map.contains_key(*k))
}

fn locate_sync_group_map(node: &serde_json::Value) -> Option<&serde_json::Map<String, serde_json::Value>> {
    match node {
        serde_json::Value::Object(map) => {
            if read_map_group_id(map).is_some() && has_group_mutation_keys(map) {
                return Some(map);
            }
            map.values().find_map(locate_sync_group_map)
        }
        serde_json::Value::Array(list) => list.iter().find_map(locate_sync_group_map),
        _ => None,
    }
}

fn extract_group_update_map(
    map: &serde_json::Map<String, serde_json::Value>,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let gid = read_map_group_id(map)?;
    let mut out = serde_json::Map::new();
    out.insert("type".into(), serde_json::Value::String("groupUpdate".into()));
    out.insert("group_id".into(), serde_json::Value::String(gid));

    let explicit_kind = ["type", "updateType", "changeType"]
        .into_iter()
        .find_map(|k| map.get(k)?.as_str().map(str::to_string));
    let inferred_kind = explicit_kind.unwrap_or_else(|| {
        if map.contains_key("members") || map.contains_key("membersAdded") {
            "membersUpdate".to_string()
        } else if ["title", "groupTitle", "groupName", "name"]
            .iter()
            .any(|k| map.contains_key(*k))
        {
            "titleUpdate".to_string()
        } else {
            "groupUpdate".to_string()
        }
    });
    out.insert("update_type".into(), serde_json::Value::String(inferred_kind));

    let member_count = map
        .get("members")
        .and_then(serde_json::Value::as_array)
        .and_then(|arr| u64::try_from(arr.len()).ok())
        .or_else(|| map.get("memberCount").and_then(serde_json::Value::as_u64));
    if let Some(cnt) = member_count {
        out.insert("member_count".into(), serde_json::Value::Number(cnt.into()));
    }

    insert_optional_array_len(
        &mut out,
        "members_added",
        map.get("membersAdded")
            .or_else(|| map.get("addedMembers"))
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice),
    );
    insert_optional_array_len(
        &mut out,
        "members_removed",
        map.get("membersRemoved")
            .or_else(|| map.get("removedMembers"))
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice),
    );

    if let Some(title) = ["title", "groupTitle", "groupName", "name"]
        .into_iter()
        .find_map(|k| map.get(k)?.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        out.insert("title".into(), serde_json::Value::String(title.to_string()));
        out.insert("title_changed".into(), serde_json::Value::Bool(true));
    }

    Some(out)
}

fn compute_turn_fingerprint(
    sender: &str,
    body_text: &str,
    event_prefixes: &[String],
    carries_attachments: bool,
) -> String {
    let mut event_kinds = Vec::new();
    for line in event_prefixes {
        if let Some((_, after_type)) = line.split_once(r#""type":"#)
            && let Some((kind_val, _)) = after_type.split_once('"')
        {
            let trimmed = kind_val.trim();
            if !trimmed.is_empty() && !event_kinds.iter().any(|existing| existing == trimmed) {
                event_kinds.push(trimmed.to_string());
            }
        }
    }
    if !body_text.trim().is_empty() {
        event_kinds.push("message".to_string());
    }
    if carries_attachments {
        event_kinds.push("attachment".to_string());
    }
    event_kinds.sort_unstable();
    event_kinds.dedup();
    let kind_key = if event_kinds.is_empty() {
        "message".to_string()
    } else {
        event_kinds.join("+")
    };

    let mut raw_basis = String::new();
    if !body_text.trim().is_empty() {
        raw_basis.push_str(body_text);
        raw_basis.push('\n');
    }
    for prefix in event_prefixes {
        raw_basis.push_str(prefix);
        raw_basis.push('\n');
    }
    if carries_attachments {
        raw_basis.push_str("[attachments]");
    }
    let normalized_basis = raw_basis
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();

    let mut hasher = DefaultHasher::new();
    "signal".hash(&mut hasher);
    sender.hash(&mut hasher);
    kind_key.as_str().hash(&mut hasher);
    normalized_basis.as_str().hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

#[allow(clippy::too_many_arguments)]
fn assemble_signal_message_content(
    is_group_chat: bool,
    group_name: Option<&str>,
    group_label: Option<&str>,
    sender: &str,
    timestamp_ms: u64,
    event_prefixes: &[String],
    body_text: &str,
    quoted_text: Option<&str>,
) -> String {
    let mut assembled = String::new();
    if is_group_chat {
        match group_name.filter(|n| !n.trim().is_empty()) {
            Some(title) => assembled.push_str(&format!("[Signal Group: {title}] {sender}: ")),
            None => assembled.push_str(&format!("[Signal Group] {sender}: ")),
        }
    }
    for prefix in event_prefixes {
        assembled.push_str(prefix);
        assembled.push('\n');
    }
    if !body_text.is_empty() {
        assembled.push_str(body_text);
        assembled.push('\n');
    }
    if let Some(quoted) = quoted_text {
        assembled.push_str(&format!("[quoted] {quoted}\n"));
    }

    if is_group_chat {
        let group_tag = group_label.unwrap_or("unknown");
        assembled.push_str(&format!(
            "[signal-meta sender={sender} ts={timestamp_ms} group={group_tag} chat_type=group]"
        ));
    } else {
        assembled.push_str(&format!(
            "[signal-meta sender={sender} ts={timestamp_ms} chat_type=direct]"
        ));
    }
    assembled
}

fn collect_mentioned_identifiers(data_msg: Option<&DataMessage>) -> Vec<String> {
    let Some(mentions) = data_msg.and_then(|dm| dm.mentions.as_ref()) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in mentions {
        if let Some(uuid) = entry.uuid.as_ref() {
            ids.push(uuid.clone());
        }
        if let Some(num) = entry.number.as_ref() {
            ids.push(num.clone());
        }
    }
    ids
}

async fn render_artifact_marker(
    artifact: &ManagedArtifact,
    filename: &str,
    media_cfg: &MediaConfig,
    owner: &MediaArtifactOwner,
) -> Option<String> {
    let stored_path = artifact.path.to_string_lossy();
    let effective_mime = artifact.mime.unwrap_or("application/octet-stream");

    match artifact.category {
        MediaCategory::Image => Some(format!("[IMAGE:{stored_path}]")),
        MediaCategory::Audio => {
            match crate::media::process_media_attachment(&stored_path, effective_mime, media_cfg, owner).await {
                MediaProcessingOutcome::AudioTranscription { text } => {
                    Some(format!("[Voice message transcription: \"{text}\"]"))
                }
                MediaProcessingOutcome::Rejected { reason } => Some(format!("[Audio attachment rejected: {reason}]")),
                MediaProcessingOutcome::Failed { stage, reason } => {
                    tracing::warn!(stage, reason, "Signal: audio STT processing failed");
                    Some(format!(
                        "<media:audio path=\"{stored_path}\" type=\"{effective_mime}\" name=\"{filename}\">"
                    ))
                }
                _ => Some(format!(
                    "<media:audio path=\"{stored_path}\" type=\"{effective_mime}\" name=\"{filename}\">"
                )),
            }
        }
        MediaCategory::Video => {
            match crate::media::process_media_attachment(&stored_path, effective_mime, media_cfg, owner).await {
                MediaProcessingOutcome::VideoFrames { markers, .. } => Some(markers),
                MediaProcessingOutcome::Rejected { reason } => Some(format!("[Video attachment rejected: {reason}]")),
                MediaProcessingOutcome::Failed { stage, reason } => {
                    tracing::warn!(stage, reason, "Signal: video frame extraction failed");
                    Some(format!(
                        "<media:video path=\"{stored_path}\" type=\"{effective_mime}\" name=\"{filename}\">"
                    ))
                }
                _ => Some(format!(
                    "<media:video path=\"{stored_path}\" type=\"{effective_mime}\" name=\"{filename}\">"
                )),
            }
        }
        _ => {
            if let Some(doc_text) = extract_document_text(&stored_path, effective_mime, filename).await {
                let formatted_doc = if doc_text.len() > MAX_INLINE_DOC_BYTES {
                    let cut = doc_text
                        .char_indices()
                        .map(|(idx, _)| idx)
                        .take_while(|&idx| idx <= MAX_INLINE_DOC_BYTES)
                        .last()
                        .unwrap_or(0);
                    let head = doc_text.get(..cut).unwrap_or("");
                    format!("{head}...\n[truncated, {} total chars]", doc_text.len())
                } else {
                    doc_text
                };
                return Some(format!("[Document: {filename}]\n{formatted_doc}\n[/Document]"));
            }

            Some(format!(
                "<media:file path=\"{stored_path}\" type=\"{effective_mime}\" name=\"{filename}\">"
            ))
        }
    }
}

fn current_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(u64::MAX)
}
