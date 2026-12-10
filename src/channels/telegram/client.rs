//! [`TelegramChannel`] state, constructors, allowlist helpers, and integration tests.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use super::inbound::BIND_SLASH_CMD;
use super::redact::{scrub_diagnostic, scrub_reqwest_error};
use crate::config::{GroupReplyMode, StreamMode};
use crate::security::pairing::PairingGuard;
use parking_lot::{Mutex, RwLock};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::task::JoinHandle;

#[cfg(not(test))]
const PRODUCTION_TELEGRAM_ORIGIN: &str = "https://api.telegram.org";

#[cfg(not(test))]
const fn initial_telegram_origin() -> &'static str {
    PRODUCTION_TELEGRAM_ORIGIN
}

/// Unbound loopback port used as default origin in unit tests so test runs fail fast locally
/// and never contact `api.telegram.org`.
#[cfg(test)]
const fn initial_telegram_origin() -> &'static str {
    "http://127.0.0.1:9"
}

/// Telegram Bot API channel integration.
pub struct TelegramChannel {
    pub(super) bot_token: String,
    pub(super) api_base: String,
    pub(super) allowlist: Arc<RwLock<Vec<String>>>,
    pub(super) pairing_guard: Option<PairingGuard>,
    pub(super) http_pool: reqwest::Client,
    pub(super) typing_worker: Mutex<Option<JoinHandle<()>>>,
    pub(super) streaming_mode: StreamMode,
    pub(super) draft_interval_ms: u64,
    pub(super) draft_timestamps: Mutex<HashMap<String, Instant>>,
    pub(super) legacy_mention_only: bool,
    pub(super) reply_mode: GroupReplyMode,
    pub(super) cached_bot_handle: Mutex<Option<String>>,
}

impl TelegramChannel {
    /// Construct a [`TelegramChannel`] with a bot token, allowlist of usernames/numeric IDs,
    /// and legacy `mention_only` flag (overridable via [`Self::with_group_reply_mode`]).
    #[must_use]
    pub fn new(bot_token: String, allowed_users: Vec<String>, mention_only: bool) -> Self {
        let cleaned_allowlist: Vec<String> = allowed_users
            .into_iter()
            .map(|item| Self::clean_handle(&item))
            .filter(|item| !item.is_empty())
            .collect();

        let pairing_guard = if cleaned_allowlist.is_empty() {
            let guard = PairingGuard::new(true, &[]);
            if let Some(one_time_code) = guard.pairing_code() {
                println!("  🔐 Telegram pairing active. One-time code: {one_time_code}");
                println!("     Send `{BIND_SLASH_CMD} <code>` from your Telegram client.");
            }
            Some(guard)
        } else {
            None
        };

        Self {
            bot_token,
            api_base: initial_telegram_origin().to_string(),
            allowlist: Arc::new(RwLock::new(cleaned_allowlist)),
            pairing_guard,
            http_pool: reqwest::Client::new(),
            typing_worker: Mutex::new(None),
            streaming_mode: StreamMode::Off,
            draft_interval_ms: 1_000,
            draft_timestamps: Mutex::new(HashMap::new()),
            legacy_mention_only: mention_only,
            reply_mode: GroupReplyMode::resolve(None, mention_only),
            cached_bot_handle: Mutex::new(None),
        }
    }

    /// Set the resolved [`GroupReplyMode`] (`Off`, `MentionOnly`, or `Smart`).
    #[must_use]
    pub const fn with_group_reply_mode(mut self, mode: GroupReplyMode) -> Self {
        self.reply_mode = mode;
        self
    }

    /// Configure progressive draft-message edits (`StreamMode` and minimum edit spacing in ms).
    #[must_use]
    pub const fn with_streaming(mut self, stream_mode: StreamMode, draft_update_interval_ms: u64) -> Self {
        self.streaming_mode = stream_mode;
        self.draft_interval_ms = draft_update_interval_ms;
        self
    }

    #[cfg(test)]
    #[must_use]
    pub(super) fn with_api_base(mut self, custom_origin: &str) -> Self {
        custom_origin.clone_into(&mut self.api_base);
        self
    }

    pub(super) fn proxy_http_client(&self) -> reqwest::Client {
        let _ = &self.http_pool;
        match crate::config::build_runtime_proxy_client("channel.telegram") {
            Ok(client) => client,
            Err(err) => {
                tracing::error!(error = %err, "failed to build proxy client for channel.telegram; using direct client");
                reqwest::Client::new()
            }
        }
    }

    pub(super) fn clean_handle(raw: &str) -> String {
        raw.trim().trim_start_matches('@').to_string()
    }

    pub(super) fn account_permitted(&self, raw_identity: &str) -> bool {
        let target = Self::clean_handle(raw_identity);
        !target.is_empty()
            && self
                .allowlist
                .read()
                .iter()
                .any(|entry| entry == "*" || entry == &target)
    }

    pub(super) fn any_account_permitted<'a, I>(&self, candidates: I) -> bool
    where
        I: IntoIterator<Item = &'a str>,
    {
        candidates.into_iter().any(|id| self.account_permitted(id))
    }

    pub(super) fn grant_runtime_allowlist(&self, identity: &str) {
        let cleaned = Self::clean_handle(identity);
        if cleaned.is_empty() {
            return;
        }
        let mut guard = self.allowlist.write();
        if !guard.iter().any(|existing| existing == &cleaned) {
            guard.push(cleaned);
        }
    }

    pub(super) fn has_active_pairing_code(&self) -> bool {
        self.pairing_guard
            .as_ref()
            .and_then(PairingGuard::pairing_code)
            .is_some()
    }

    pub(super) fn scrub_text(&self, text: &str) -> String {
        scrub_diagnostic(&self.bot_token, text)
    }

    pub(super) fn scrub_http_error(&self, err: reqwest::Error) -> anyhow::Error {
        scrub_reqwest_error(&self.bot_token, err)
    }

    pub(super) async fn read_scrubbed_body(&self, response: reqwest::Response) -> String {
        match response.text().await {
            Ok(raw) => self.scrub_text(&raw),
            Err(err) => format!("<unreadable body: {}>", self.scrub_http_error(err)),
        }
    }

    pub(super) fn scrubbed_api_description(&self, payload: &Value) -> String {
        let raw_desc = payload
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("unspecified Bot API error");
        self.scrub_text(raw_desc)
    }
}

impl Drop for TelegramChannel {
    fn drop(&mut self) {
        if let Some(worker) = self.typing_worker.get_mut().take() {
            worker.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::inbound::{locate_bot_handle_spans, parse_bind_command_code, strip_bot_handles_and_collapse};
    use super::super::redact::REDACTED_MARKER;
    use super::*;
    use crate::channels::traits::{Channel, ChatKind, SendMessage};
    use serde_json::json;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const MOCK_SECRET: &str = "888777666:AASecretLeakCanaryToken_0123456789";
    const IO_TIMEOUT: Duration = Duration::from_secs(8);

    async fn spawn_aborting_server() -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("test: bind loopback");
        let addr = listener.local_addr().expect("test: loopback addr");
        let worker = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                drop(socket);
            }
        });
        (format!("http://{addr}"), worker)
    }

    async fn spawn_fixed_http_server(status: &str, body: &str, max_reqs: usize) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("test: bind loopback");
        let addr = listener.local_addr().expect("test: loopback addr");
        let wire = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let worker = tokio::spawn(async move {
            for _ in 0..max_reqs {
                let Ok(Ok((mut socket, _))) = tokio::time::timeout(IO_TIMEOUT, listener.accept()).await else {
                    return;
                };
                let mut sink = [0_u8; 4096];
                let _ = tokio::time::timeout(IO_TIMEOUT, (&mut socket).take(4096).read(&mut sink)).await;
                let _ = socket.write_all(wire.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{addr}"), worker)
    }

    #[test]
    fn allowlist_pairing_and_bind_command_semantics() {
        let unpaired = TelegramChannel::new("tok".into(), Vec::new(), false);
        assert_eq!(unpaired.name(), "telegram");
        assert!(
            unpaired.has_active_pairing_code(),
            "empty allowlist must activate pairing"
        );
        assert!(!unpaired.account_permitted("prx_user"));

        let explicit = TelegramChannel::new("tok".into(), vec!["@prx_user".into(), "424242".into()], false);
        assert!(!explicit.has_active_pairing_code());
        assert!(explicit.account_permitted("prx_user"));
        assert!(explicit.account_permitted("@prx_user"));
        assert!(!explicit.account_permitted("PRX_USER"), "handles remain case-sensitive");
        assert!(!explicit.account_permitted(""));
        assert!(explicit.any_account_permitted(["unknown", "424242"]));

        assert_eq!(parse_bind_command_code("/bind 918273"), Some("918273"));
        assert_eq!(parse_bind_command_code("/bind@prx_bot 918273"), Some("918273"));
        assert_eq!(parse_bind_command_code("/bind"), None);
        assert_eq!(parse_bind_command_code("/help 918273"), None);
    }

    #[test]
    fn group_mention_reply_to_bot_forum_thread_and_bot_flag_classification() {
        let ch =
            TelegramChannel::new("tok".into(), vec!["*".into()], true).with_group_reply_mode(GroupReplyMode::Smart);
        *ch.cached_bot_handle.lock() = Some("prx_bot".into());

        let reply_topic = json!({
            "update_id": 100,
            "message": {
                "message_id": 501,
                "message_thread_id": 77,
                "text": "follow-up details here",
                "from": { "id": 12, "username": "prx_user", "first_name": "Operator", "is_bot": false },
                "chat": { "id": -100_999, "type": "supergroup", "title": "Ops Room" },
                "reply_to_message": {
                    "from": { "id": 900, "username": "PRX_Bot", "is_bot": true }
                }
            }
        });
        let msg = ch
            .convert_update_to_message(&reply_topic)
            .expect("test: smart reply-to-bot parses");
        assert_eq!(msg.id, "telegram_-100999_501");
        assert_eq!(msg.reply_target, "-100999:77");
        assert_eq!(msg.thread_ts.as_deref(), Some("77"));
        assert_eq!(msg.chat_kind, ChatKind::Thread);
        assert_eq!(msg.chat_title.as_deref(), Some("Ops Room"));
        assert!(msg.mentioned, "reply-to-bot must set mentioned=true");
        assert!(msg.is_group_hint);
        assert!(!msg.sender_is_bot);
        assert_eq!(msg.content, "[Telegram Group] Operator: follow-up details here");

        let unmentioned = json!({
            "update_id": 101,
            "message": {
                "message_id": 502,
                "text": "casual room chatter",
                "from": { "id": 13, "username": "peer_bot", "is_bot": true },
                "chat": { "id": -100_999, "type": "group", "title": "Ops Room" }
            }
        });
        let smart_unmentioned = ch
            .convert_update_to_message(&unmentioned)
            .expect("test: smart passes unmentioned");
        assert_eq!(smart_unmentioned.chat_kind, ChatKind::Group);
        assert_eq!(smart_unmentioned.thread_ts, None);
        assert!(!smart_unmentioned.mentioned);
        assert!(smart_unmentioned.is_group_hint);
        assert!(smart_unmentioned.sender_is_bot);

        let mention_only_ch = TelegramChannel::new("tok".into(), vec!["*".into()], false)
            .with_group_reply_mode(GroupReplyMode::MentionOnly);
        *mention_only_ch.cached_bot_handle.lock() = Some("prx_bot".into());
        assert!(mention_only_ch.convert_update_to_message(&unmentioned).is_none());

        let mentioned_in_group = json!({
            "update_id": 102,
            "message": {
                "message_id": 503,
                "text": "hey @PRX_Bot check health",
                "from": { "id": 12, "username": "prx_user", "first_name": "Operator" },
                "chat": { "id": -100_999, "type": "group" }
            }
        });
        let stripped = mention_only_ch
            .convert_update_to_message(&mentioned_in_group)
            .expect("test: MentionOnly admits @bot message");
        assert_eq!(stripped.content, "[Telegram Group] Operator: hey check health");
        assert!(stripped.mentioned);

        let off_ch =
            TelegramChannel::new("tok".into(), vec!["*".into()], true).with_group_reply_mode(GroupReplyMode::Off);
        assert!(off_ch.convert_update_to_message(&unmentioned).is_some());
    }

    #[test]
    fn mention_span_locator_enforces_word_boundaries() {
        assert_eq!(locate_bot_handle_spans("hello @prx_bot!", "prx_bot").len(), 1);
        assert_eq!(locate_bot_handle_spans("email user@prx_bot", "prx_bot"), Vec::new());
        assert_eq!(locate_bot_handle_spans("wrong @prx_bot_2", "prx_bot"), Vec::new());
        assert_eq!(
            strip_bot_handles_and_collapse("@prx_bot   @PRX_BOT  status", "prx_bot").as_deref(),
            Some("status")
        );
        assert_eq!(strip_bot_handles_and_collapse("@prx_bot", "prx_bot"), None);
    }

    #[tokio::test]
    async fn secret_url_transport_and_echoed_http_errors_never_expose_bot_token() {
        let (closed_origin, abort_handle) = spawn_aborting_server().await;
        let ch = TelegramChannel::new(MOCK_SECRET.into(), vec!["*".into()], false).with_api_base(&closed_origin);

        let poll_err = tokio::time::timeout(IO_TIMEOUT, ch.poll_updates_batch(0))
            .await
            .expect("test: poll timeout")
            .expect_err("test: closed socket fails");
        let rendered_poll = format!("{poll_err:#}");
        assert!(rendered_poll.starts_with("Telegram poll error: "));
        assert!(!rendered_poll.contains(MOCK_SECRET));

        let send_err = tokio::time::timeout(IO_TIMEOUT, ch.deliver_text_chunks("ping", "123", None))
            .await
            .expect("test: send timeout")
            .expect_err("test: closed socket fails");
        assert!(!format!("{send_err:#}").contains(MOCK_SECRET));
        abort_handle.abort();

        let echoed_body =
            format!("{{\"ok\":false,\"error_code\":404,\"description\":\"Not Found: /bot{MOCK_SECRET}/sendMessage\"}}");
        let (http_origin, http_handle) = spawn_fixed_http_server("404 Not Found", &echoed_body, 3).await;
        let ch_http = TelegramChannel::new(MOCK_SECRET.into(), vec!["*".into()], false).with_api_base(&http_origin);

        let http_err = tokio::time::timeout(IO_TIMEOUT, ch_http.deliver_text_chunks("ping", "123", None))
            .await
            .expect("test: http timeout")
            .expect_err("test: 404 fails");
        let msg = http_err.to_string();
        assert!(msg.contains(REDACTED_MARKER));
        assert!(!msg.contains(MOCK_SECRET));
        http_handle.abort();
    }

    #[tokio::test]
    async fn draft_streaming_and_typing_lifecycle() {
        let silent = TelegramChannel::new("tok".into(), vec!["*".into()], false);
        assert!(!silent.supports_draft_updates());
        assert_eq!(
            silent
                .send_draft(&SendMessage::new("hi", "100"))
                .await
                .expect("test: off draft"),
            None
        );

        let streaming =
            TelegramChannel::new("tok".into(), vec!["*".into()], false).with_streaming(StreamMode::Partial, 60_000);
        assert!(streaming.supports_draft_updates());
        streaming.draft_timestamps.lock().insert("100".into(), Instant::now());
        streaming
            .update_draft("100:55", "42", "updated")
            .await
            .expect("test: rate-limited draft update succeeds");

        streaming.start_typing("100:55").await.expect("test: start typing");
        assert!(streaming.typing_worker.lock().is_some());
        streaming.stop_typing("100:55").await.expect("test: stop typing");
        assert!(streaming.typing_worker.lock().is_none());
    }
}
