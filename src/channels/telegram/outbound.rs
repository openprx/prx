//! Outbound Telegram Bot API delivery: Markdown/plain chunking, multipart/URL media, drafts, and [`Channel`].

use super::TelegramChannel;
use super::inbound::{LONG_POLL_LIVENESS_SLACK_SECS, LONG_POLL_WINDOW_SECS};
use super::media::{
    OutboundMediaItem, TELEGRAM_CHAR_LIMIT, TelegramMediaKind, extract_media_directives, inspect_outbound_attachment,
    is_remote_http_url, parse_standalone_media_path, refine_local_file_kind, split_telegram_text,
    strip_tool_xml_blocks,
};
use super::redact::{redact_url_origin_only, scrub_reqwest_error};
use crate::channels::activity::LivenessModel;
use crate::channels::traits::{Channel, ChannelMessage, OutboundAttachment, SendMessage};
use crate::config::StreamMode;
use anyhow::{Result, bail};
use async_trait::async_trait;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const INTER_CHUNK_DELAY_MS: u64 = 100;
const HEALTH_CHECK_DEADLINE_SECS: u64 = 5;
const TYPING_LOOP_INTERVAL_SECS: u64 = 4;

fn utf8_prefix_within_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut safe_end = 0;
    for (idx, ch) in text.char_indices() {
        let next_end = idx + ch.len_utf8();
        if next_end > max_bytes {
            break;
        }
        safe_end = next_end;
    }
    text.get(..safe_end).unwrap_or("")
}

impl TelegramChannel {
    /// Split `recipient` (`"chat_id"` or `"chat_id:topic_id"`) into `(chat_id, Option<topic_id>)`,
    /// falling back to `fallback_thread` when `recipient` carries no `:topic_id` suffix.
    pub(super) fn split_target_and_topic(recipient: &str, fallback_thread: Option<&str>) -> (String, Option<String>) {
        if let Some((chat, topic)) = recipient.split_once(':') {
            return (chat.to_string(), Some(topic.to_string()));
        }
        let topic = fallback_thread
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        (recipient.to_string(), topic)
    }

    pub(super) async fn deliver_text_chunks(&self, body: &str, chat_id: &str, thread_id: Option<&str>) -> Result<()> {
        let segments = split_telegram_text(body);
        let total = segments.len();

        for (idx, segment) in segments.iter().enumerate() {
            let decorated = if total <= 1 {
                segment.clone()
            } else if idx == 0 {
                format!("{segment}\n\n(continues...)")
            } else if idx + 1 == total {
                format!("(continued)\n\n{segment}")
            } else {
                format!("(continued)\n\n{segment}\n\n(continues...)")
            };

            self.post_single_text_chunk(chat_id, thread_id, &decorated).await?;

            if idx + 1 < total {
                tokio::time::sleep(Duration::from_millis(INTER_CHUNK_DELAY_MS)).await;
            }
        }

        Ok(())
    }

    async fn post_single_text_chunk(&self, chat_id: &str, thread_id: Option<&str>, text: &str) -> Result<()> {
        let mut md_payload = json!({
            "chat_id": chat_id,
            "text": text,
            "parse_mode": "Markdown",
        });
        if let (Some(tid), Some(map)) = (thread_id, md_payload.as_object_mut()) {
            map.insert("message_thread_id".to_string(), Value::String(tid.to_string()));
        }

        let md_resp = self
            .proxy_http_client()
            .post(self.api_url("sendMessage"))
            .json(&md_payload)
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err))?;

        if md_resp.status().is_success() {
            return Ok(());
        }

        let md_status = md_resp.status();
        let md_diag = self.read_scrubbed_body(md_resp).await;
        tracing::warn!(
            status = ?md_status,
            "Telegram sendMessage rejected Markdown payload; retrying as plain text"
        );

        let mut plain_payload = json!({
            "chat_id": chat_id,
            "text": text,
        });
        if let (Some(tid), Some(map)) = (thread_id, plain_payload.as_object_mut()) {
            map.insert("message_thread_id".to_string(), Value::String(tid.to_string()));
        }

        let plain_resp = self
            .proxy_http_client()
            .post(self.api_url("sendMessage"))
            .json(&plain_payload)
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err))?;

        if !plain_resp.status().is_success() {
            let plain_status = plain_resp.status();
            let plain_diag = self.read_scrubbed_body(plain_resp).await;
            bail!("Telegram sendMessage failed (markdown {md_status}: {md_diag}; plain {plain_status}: {plain_diag})");
        }

        Ok(())
    }

    async fn upload_multipart_bytes(
        &self,
        api_method: &str,
        field_key: &str,
        chat_id: &str,
        thread_id: Option<&str>,
        payload_bytes: Vec<u8>,
        file_name: &str,
        caption: Option<&str>,
    ) -> Result<()> {
        let part = Part::bytes(payload_bytes).file_name(file_name.to_string());
        let mut form = Form::new()
            .text("chat_id", chat_id.to_string())
            .part(field_key.to_string(), part);

        if let Some(tid) = thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }
        if let Some(cap) = caption {
            form = form.text("caption", cap.to_string());
        }

        let resp = self
            .proxy_http_client()
            .post(self.api_url(api_method))
            .multipart(form)
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err))?;

        if !resp.status().is_success() {
            let diag = self.read_scrubbed_body(resp).await;
            bail!("Telegram {api_method} failed: {diag}");
        }

        tracing::info!(chat_id = %chat_id, file_name = %file_name, "Telegram {api_method} delivered");
        Ok(())
    }

    async fn upload_local_file(
        &self,
        api_method: &str,
        field_key: &str,
        default_filename: &str,
        chat_id: &str,
        thread_id: Option<&str>,
        file_path: &Path,
        caption: Option<&str>,
    ) -> Result<()> {
        let name = file_path
            .file_name()
            .and_then(|os| os.to_str())
            .unwrap_or(default_filename);
        let bytes = tokio::fs::read(file_path).await?;
        self.upload_multipart_bytes(api_method, field_key, chat_id, thread_id, bytes, name, caption)
            .await
    }

    pub(super) async fn deliver_remote_media_url(
        &self,
        api_method: &str,
        field_key: &str,
        chat_id: &str,
        thread_id: Option<&str>,
        remote_url: &str,
        caption: Option<&str>,
    ) -> Result<()> {
        let mut payload = json!({
            "chat_id": chat_id,
        });
        if let Some(map) = payload.as_object_mut() {
            map.insert(field_key.to_string(), Value::String(remote_url.to_string()));
            if let Some(tid) = thread_id {
                map.insert("message_thread_id".to_string(), Value::String(tid.to_string()));
            }
            if let Some(cap) = caption {
                map.insert("caption".to_string(), Value::String(cap.to_string()));
            }
        }

        let resp = self
            .proxy_http_client()
            .post(self.api_url(api_method))
            .json(&payload)
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err))?;

        if !resp.status().is_success() {
            let diag = self.read_scrubbed_body(resp).await;
            bail!("Telegram {api_method} by URL failed: {diag}");
        }

        tracing::info!(
            chat_id = %chat_id,
            origin = %redact_url_origin_only(remote_url),
            "Telegram {api_method} (URL) delivered"
        );
        Ok(())
    }

    async fn dispatch_media_item(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        item: &OutboundMediaItem,
    ) -> Result<()> {
        let location = item.location.trim();
        if is_remote_http_url(location) {
            return match item.kind {
                TelegramMediaKind::Photo => self.send_photo_by_url(chat_id, thread_id, location, None).await,
                TelegramMediaKind::Document => self.send_document_by_url(chat_id, thread_id, location, None).await,
                TelegramMediaKind::Video => self.send_video_by_url(chat_id, thread_id, location, None).await,
                TelegramMediaKind::Audio => self.send_audio_by_url(chat_id, thread_id, location, None).await,
                TelegramMediaKind::Voice => self.send_voice_by_url(chat_id, thread_id, location, None).await,
            };
        }

        let local_path = Path::new(location);
        if !local_path.exists() {
            bail!("Telegram attachment file does not exist: {location}");
        }

        let effective_kind = refine_local_file_kind(local_path, item.kind).await;
        match effective_kind {
            TelegramMediaKind::Photo => self.send_photo(chat_id, thread_id, local_path, None).await,
            TelegramMediaKind::Document => self.send_document(chat_id, thread_id, local_path, None).await,
            TelegramMediaKind::Video => self.send_video(chat_id, thread_id, local_path, None).await,
            TelegramMediaKind::Audio => self.send_audio(chat_id, thread_id, local_path, None).await,
            TelegramMediaKind::Voice => self.send_voice(chat_id, thread_id, local_path, None).await,
        }
    }

    /// Upload a local document file to `chat_id` via `sendDocument`.
    pub async fn send_document(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_path: &Path,
        caption: Option<&str>,
    ) -> Result<()> {
        self.upload_local_file(
            "sendDocument",
            "document",
            "file",
            chat_id,
            thread_id,
            file_path,
            caption,
        )
        .await
    }

    /// Upload an in-memory document buffer to `chat_id` via `sendDocument`.
    pub async fn send_document_bytes(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_bytes: Vec<u8>,
        file_name: &str,
        caption: Option<&str>,
    ) -> Result<()> {
        self.upload_multipart_bytes(
            "sendDocument",
            "document",
            chat_id,
            thread_id,
            file_bytes,
            file_name,
            caption,
        )
        .await
    }

    /// Upload a local image file to `chat_id` via `sendPhoto`.
    pub async fn send_photo(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_path: &Path,
        caption: Option<&str>,
    ) -> Result<()> {
        self.upload_local_file(
            "sendPhoto",
            "photo",
            "photo.jpg",
            chat_id,
            thread_id,
            file_path,
            caption,
        )
        .await
    }

    /// Upload an in-memory image buffer to `chat_id` via `sendPhoto`.
    pub async fn send_photo_bytes(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_bytes: Vec<u8>,
        file_name: &str,
        caption: Option<&str>,
    ) -> Result<()> {
        self.upload_multipart_bytes("sendPhoto", "photo", chat_id, thread_id, file_bytes, file_name, caption)
            .await
    }

    /// Upload a local video file to `chat_id` via `sendVideo`.
    pub async fn send_video(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_path: &Path,
        caption: Option<&str>,
    ) -> Result<()> {
        self.upload_local_file(
            "sendVideo",
            "video",
            "video.mp4",
            chat_id,
            thread_id,
            file_path,
            caption,
        )
        .await
    }

    /// Upload a local audio track to `chat_id` via `sendAudio`.
    pub async fn send_audio(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_path: &Path,
        caption: Option<&str>,
    ) -> Result<()> {
        self.upload_local_file(
            "sendAudio",
            "audio",
            "audio.mp3",
            chat_id,
            thread_id,
            file_path,
            caption,
        )
        .await
    }

    /// Upload a local OGG/Opus voice note to `chat_id` via `sendVoice`.
    pub async fn send_voice(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_path: &Path,
        caption: Option<&str>,
    ) -> Result<()> {
        self.upload_local_file(
            "sendVoice",
            "voice",
            "voice.ogg",
            chat_id,
            thread_id,
            file_path,
            caption,
        )
        .await
    }

    /// Instruct Telegram to fetch and deliver a document by remote URL.
    pub async fn send_document_by_url(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        url: &str,
        caption: Option<&str>,
    ) -> Result<()> {
        self.deliver_remote_media_url("sendDocument", "document", chat_id, thread_id, url, caption)
            .await
    }

    /// Instruct Telegram to fetch and deliver a photo by remote URL.
    pub async fn send_photo_by_url(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        url: &str,
        caption: Option<&str>,
    ) -> Result<()> {
        self.deliver_remote_media_url("sendPhoto", "photo", chat_id, thread_id, url, caption)
            .await
    }

    /// Instruct Telegram to fetch and deliver a video by remote URL.
    pub async fn send_video_by_url(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        url: &str,
        caption: Option<&str>,
    ) -> Result<()> {
        self.deliver_remote_media_url("sendVideo", "video", chat_id, thread_id, url, caption)
            .await
    }

    /// Instruct Telegram to fetch and deliver an audio file by remote URL.
    pub async fn send_audio_by_url(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        url: &str,
        caption: Option<&str>,
    ) -> Result<()> {
        self.deliver_remote_media_url("sendAudio", "audio", chat_id, thread_id, url, caption)
            .await
    }

    /// Instruct Telegram to fetch and deliver a voice message by remote URL.
    pub async fn send_voice_by_url(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        url: &str,
        caption: Option<&str>,
    ) -> Result<()> {
        self.deliver_remote_media_url("sendVoice", "voice", chat_id, thread_id, url, caption)
            .await
    }
}

#[async_trait]
impl Channel for TelegramChannel {
    fn name(&self) -> &str {
        "telegram"
    }

    fn outbound_attachment(&self, text: &str) -> Option<OutboundAttachment> {
        inspect_outbound_attachment(text)
    }

    fn liveness_expectation(&self) -> LivenessModel {
        LivenessModel::Bounded(Duration::from_secs(
            LONG_POLL_WINDOW_SECS + LONG_POLL_LIVENESS_SLACK_SECS,
        ))
    }

    fn bot_identity(&self) -> Option<String> {
        self.cached_bot_handle
            .lock()
            .as_deref()
            .map(|h| h.trim().trim_start_matches('@'))
            .filter(|h| !h.is_empty())
            .map(|h| format!("@{h}"))
    }

    fn supports_draft_updates(&self) -> bool {
        self.streaming_mode != StreamMode::Off
    }

    async fn send_draft(&self, message: &SendMessage) -> Result<Option<String>> {
        if self.streaming_mode == StreamMode::Off {
            return Ok(None);
        }

        let (chat_id, thread_id) = Self::split_target_and_topic(&message.recipient, message.thread_ts.as_deref());
        let seed_text = if message.content.is_empty() {
            "..."
        } else {
            message.content.as_str()
        };

        let mut payload = json!({
            "chat_id": chat_id,
            "text": seed_text,
        });
        if let (Some(tid), Some(map)) = (thread_id, payload.as_object_mut()) {
            map.insert("message_thread_id".to_string(), Value::String(tid));
        }

        let resp = self
            .http_pool
            .post(self.api_url("sendMessage"))
            .json(&payload)
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err))?;

        if !resp.status().is_success() {
            let diag = self.read_scrubbed_body(resp).await;
            bail!("Telegram draft sendMessage failed: {diag}");
        }

        let parsed: Value = resp.json().await.map_err(|err| self.scrub_http_error(err))?;
        let draft_id = parsed
            .get("result")
            .and_then(|res| res.get("message_id"))
            .and_then(Value::as_i64)
            .map(|id| id.to_string());

        self.draft_timestamps.lock().insert(chat_id, Instant::now());
        Ok(draft_id)
    }

    async fn update_draft(&self, recipient: &str, message_id: &str, text: &str) -> Result<()> {
        let (chat_id, _thread_id) = Self::split_target_and_topic(recipient, None);

        {
            let guard = self.draft_timestamps.lock();
            if let Some(prev) = guard.get(&chat_id) {
                let elapsed_ms = u64::try_from(prev.elapsed().as_millis()).unwrap_or(u64::MAX);
                if elapsed_ms < self.draft_interval_ms {
                    return Ok(());
                }
            }
        }

        let preview = utf8_prefix_within_bytes(text, TELEGRAM_CHAR_LIMIT);
        let Ok(numeric_msg_id) = message_id.parse::<i64>() else {
            tracing::warn!(message_id = %message_id, "Telegram: invalid numeric draft message_id");
            return Ok(());
        };

        let resp = self
            .http_pool
            .post(self.api_url("editMessageText"))
            .json(&json!({
                "chat_id": chat_id,
                "message_id": numeric_msg_id,
                "text": preview,
            }))
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err))?;

        if resp.status().is_success() {
            self.draft_timestamps.lock().insert(chat_id, Instant::now());
        } else {
            let status = resp.status();
            let diag = self.read_scrubbed_body(resp).await;
            tracing::debug!(status = ?status, "Telegram draft editMessageText skipped: {diag}");
        }

        Ok(())
    }

    async fn finalize_draft(&self, recipient: &str, message_id: &str, text: &str) -> Result<()> {
        let sanitized = strip_tool_xml_blocks(text);
        let (chat_id, thread_id) = Self::split_target_and_topic(recipient, None);
        self.draft_timestamps.lock().remove(&chat_id);

        let Ok(numeric_msg_id) = message_id.parse::<i64>() else {
            tracing::warn!(message_id = %message_id, "Telegram: invalid draft message_id during finalize; sending chunks");
            return self
                .deliver_text_chunks(&sanitized, &chat_id, thread_id.as_deref())
                .await;
        };

        if sanitized.len() > TELEGRAM_CHAR_LIMIT {
            let _ = self
                .http_pool
                .post(self.api_url("deleteMessage"))
                .json(&json!({
                    "chat_id": chat_id,
                    "message_id": numeric_msg_id,
                }))
                .send()
                .await
                .map_err(|err| self.scrub_http_error(err));

            return self
                .deliver_text_chunks(&sanitized, &chat_id, thread_id.as_deref())
                .await;
        }

        let md_resp = self
            .http_pool
            .post(self.api_url("editMessageText"))
            .json(&json!({
                "chat_id": chat_id,
                "message_id": numeric_msg_id,
                "text": sanitized,
                "parse_mode": "Markdown",
            }))
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err))?;

        if md_resp.status().is_success() {
            return Ok(());
        }

        let plain_resp = self
            .http_pool
            .post(self.api_url("editMessageText"))
            .json(&json!({
                "chat_id": chat_id,
                "message_id": numeric_msg_id,
                "text": sanitized,
            }))
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err))?;

        if plain_resp.status().is_success() {
            return Ok(());
        }

        tracing::warn!("Telegram finalize_draft edit failed; falling back to chunked sendMessage");
        self.deliver_text_chunks(&sanitized, &chat_id, thread_id.as_deref())
            .await
    }

    async fn cancel_draft(&self, recipient: &str, message_id: &str) -> Result<()> {
        let (chat_id, _thread_id) = Self::split_target_and_topic(recipient, None);
        self.draft_timestamps.lock().remove(&chat_id);

        let Ok(numeric_msg_id) = message_id.parse::<i64>() else {
            return Ok(());
        };

        let resp = self
            .http_pool
            .post(self.api_url("deleteMessage"))
            .json(&json!({
                "chat_id": chat_id,
                "message_id": numeric_msg_id,
            }))
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let diag = self.read_scrubbed_body(resp).await;
            tracing::debug!(status = ?status, "Telegram cancel_draft deleteMessage failed: {diag}");
        }

        Ok(())
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        let cleaned = strip_tool_xml_blocks(&message.content);
        let (chat_id, thread_id) = Self::split_target_and_topic(&message.recipient, message.thread_ts.as_deref());
        let topic_ref = thread_id.as_deref();

        let (remaining_prose, directives) = extract_media_directives(&cleaned);
        if !directives.is_empty() {
            if !remaining_prose.is_empty() {
                self.deliver_text_chunks(&remaining_prose, &chat_id, topic_ref).await?;
            }
            for directive in &directives {
                self.dispatch_media_item(&chat_id, topic_ref, directive).await?;
            }
            return Ok(());
        }

        if let Some(standalone) = parse_standalone_media_path(&cleaned) {
            return self.dispatch_media_item(&chat_id, topic_ref, &standalone).await;
        }

        self.deliver_text_chunks(&cleaned, &chat_id, topic_ref).await
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        self.run_long_poll_loop(tx).await
    }

    async fn health_check(&self) -> bool {
        let window = Duration::from_secs(HEALTH_CHECK_DEADLINE_SECS);
        match tokio::time::timeout(window, self.check_get_me_ok()).await {
            Ok(Ok(ok)) => ok,
            Ok(Err(err)) => {
                tracing::debug!("Telegram health probe error: {err}");
                false
            }
            Err(_) => {
                tracing::debug!("Telegram health probe timed out");
                false
            }
        }
    }

    async fn start_typing(&self, recipient: &str) -> Result<()> {
        self.stop_typing(recipient).await?;

        let client = self.proxy_http_client();
        let endpoint = self.api_url("sendChatAction");
        let secret = self.bot_token.clone();
        let (chat_id, thread_id) = Self::split_target_and_topic(recipient, None);

        let worker = tokio::spawn(async move {
            loop {
                let mut payload = json!({
                    "chat_id": chat_id,
                    "action": "typing",
                });
                if let (Some(tid), Some(map)) = (thread_id.as_deref(), payload.as_object_mut()) {
                    map.insert("message_thread_id".to_string(), Value::String(tid.to_string()));
                }
                let _ = client
                    .post(&endpoint)
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|err| scrub_reqwest_error(&secret, err));
                tokio::time::sleep(Duration::from_secs(TYPING_LOOP_INTERVAL_SECS)).await;
            }
        });

        *self.typing_worker.lock() = Some(worker);
        Ok(())
    }

    async fn stop_typing(&self, _recipient: &str) -> Result<()> {
        let existing = self.typing_worker.lock().take();
        if let Some(worker) = existing {
            worker.abort();
        }
        Ok(())
    }
}
