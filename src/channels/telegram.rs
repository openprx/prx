#![allow(clippy::print_stdout, clippy::print_stderr)]

use super::traits::{Channel, ChannelMessage, ChatKind, OutboundAttachment, SendMessage};
use crate::config::{Config, StreamMode};
use crate::security::pairing::PairingGuard;
use anyhow::Context;
use async_trait::async_trait;
use parking_lot::Mutex;
use parking_lot::RwLock;
use reqwest::multipart::{Form, Part};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::fs;

mod attachments;
use attachments::{
    TelegramAttachment, TelegramAttachmentKind, is_http_url, parse_attachment_markers, parse_path_only_attachment,
    parsed_outbound_attachment, read_attachment_header, split_message_for_telegram, strip_tool_call_tags,
};

/// Telegram's maximum message length for text messages
const TELEGRAM_MAX_MESSAGE_LENGTH: usize = 4096;
/// Server-side long-poll window requested from `getUpdates`.
///
/// Telegram answers a long poll within this window *even when it has nothing to
/// deliver*. That promise is what lets a normal long wait be told apart from a
/// wedged one without imposing any client-side timeout: waiting is expected up
/// to this window, and silence far beyond it means the call will never return.
const TELEGRAM_LONG_POLL_TIMEOUT_SECS: u64 = 30;
/// Slack added to the long-poll window before a round-trip is considered late,
/// covering request latency and the fixed sleeps taken on transport/API errors.
const TELEGRAM_LONG_POLL_GRACE_SECS: u64 = 15;
const TELEGRAM_BIND_COMMAND: &str = "/bind";

/// Telegram channel — long-polls the Bot API for updates
pub struct TelegramChannel {
    bot_token: String,
    /// The Bot API origin: Telegram's, or a local listener in a test.
    api_base: String,
    allowed_users: Arc<RwLock<Vec<String>>>,
    pairing: Option<PairingGuard>,
    client: reqwest::Client,
    typing_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    stream_mode: StreamMode,
    draft_update_interval_ms: u64,
    last_draft_edit: Mutex<std::collections::HashMap<String, std::time::Instant>>,
    mention_only: bool,
    /// Effective group reply mode. In `Smart` mode the channel layer stops
    /// dropping non-@ group messages and instead tags them with a
    /// `mentioned` / `is_group_hint` so the central pipeline can decide.
    group_reply_mode: crate::config::GroupReplyMode,
    bot_username: Mutex<Option<String>>,
}

/// What replaces the bot token, and the path of a media URL, in diagnostics.
const TELEGRAM_REDACTION_MARKER: &str = "[REDACTED]";
/// Longest diagnostic text kept from a Bot API response body or error, in characters.
const TELEGRAM_DIAGNOSTIC_MAX_CHARS: usize = 512;
/// Appended to a diagnostic text that was cut at `TELEGRAM_DIAGNOSTIC_MAX_CHARS`.
const TELEGRAM_DIAGNOSTIC_TRUNCATED: &str = "… [truncated]";

/// The form of a media URL that may be logged: scheme and host only.
///
/// A Telegram file URL (`https://api.telegram.org/file/bot<TOKEN>/…`) carries
/// the bot token in its path, and other hosts sign their URLs in the path or
/// the query, so neither is ever written to a log.
fn loggable_media_url(url: &str) -> String {
    reqwest::Url::parse(url).map_or_else(
        // Not a URL (a Telegram file id, for example): nothing of it is safe to show.
        |_| TELEGRAM_REDACTION_MARKER.to_string(),
        |parsed| {
            parsed.host_str().map_or_else(
                || format!("{}:{TELEGRAM_REDACTION_MARKER}", parsed.scheme()),
                |host| format!("{}://{host}/{TELEGRAM_REDACTION_MARKER}", parsed.scheme()),
            )
        },
    )
}

/// Telegram's Bot API origin.
const TELEGRAM_API_BASE: &str = "https://api.telegram.org";

/// The Bot API origin a channel starts with.
#[cfg(not(test))]
const fn default_api_base() -> &'static str {
    TELEGRAM_API_BASE
}

/// The Bot API origin a channel starts with in a test build: a loopback port
/// nothing listens on, so a test's Bot API call fails at once and never
/// reaches Telegram (D-081).
#[cfg(test)]
const fn default_api_base() -> &'static str {
    "http://127.0.0.1:9"
}

impl TelegramChannel {
    /// Send every Bot API call to `api_base` instead.
    #[cfg(test)]
    fn with_api_base(mut self, api_base: &str) -> Self {
        api_base.clone_into(&mut self.api_base);
        self
    }

    pub fn new(bot_token: String, allowed_users: Vec<String>, mention_only: bool) -> Self {
        let normalized_allowed = Self::normalize_allowed_users(allowed_users);
        let pairing = if normalized_allowed.is_empty() {
            let guard = PairingGuard::new(true, &[]);
            if let Some(code) = guard.pairing_code() {
                println!("  🔐 Telegram pairing required. One-time bind code: {code}");
                println!("     Send `{TELEGRAM_BIND_COMMAND} <code>` from your Telegram account.");
            }
            Some(guard)
        } else {
            None
        };

        Self {
            bot_token,
            api_base: default_api_base().to_string(),
            allowed_users: Arc::new(RwLock::new(normalized_allowed)),
            pairing,
            client: reqwest::Client::new(),
            stream_mode: StreamMode::Off,
            draft_update_interval_ms: 1000,
            last_draft_edit: Mutex::new(std::collections::HashMap::new()),
            typing_handle: Mutex::new(None),
            mention_only,
            // Default preserves legacy behavior; overridden via
            // `with_group_reply_mode` from config when smart mode is enabled.
            group_reply_mode: crate::config::GroupReplyMode::resolve(None, mention_only),
            bot_username: Mutex::new(None),
        }
    }

    /// Set the effective group reply mode (resolved from config).
    #[must_use]
    pub const fn with_group_reply_mode(mut self, mode: crate::config::GroupReplyMode) -> Self {
        self.group_reply_mode = mode;
        self
    }

    /// Configure streaming mode for progressive draft updates.
    pub const fn with_streaming(mut self, stream_mode: StreamMode, draft_update_interval_ms: u64) -> Self {
        self.stream_mode = stream_mode;
        self.draft_update_interval_ms = draft_update_interval_ms;
        self
    }

    /// Parse reply_target into (chat_id, optional thread_id).
    fn parse_reply_target(reply_target: &str) -> (String, Option<String>) {
        if let Some((chat_id, thread_id)) = reply_target.split_once(':') {
            (chat_id.to_string(), Some(thread_id.to_string()))
        } else {
            (reply_target.to_string(), None)
        }
    }

    fn http_client(&self) -> reqwest::Client {
        crate::config::build_runtime_proxy_client("channel.telegram")
            .map_err(|e| {
                tracing::error!("proxy build failed for channel.telegram, using direct: {e}");
                e
            })
            .unwrap_or_else(|_| reqwest::Client::new())
    }

    fn normalize_identity(value: &str) -> String {
        value.trim().trim_start_matches('@').to_string()
    }

    fn normalize_allowed_users(allowed_users: Vec<String>) -> Vec<String> {
        allowed_users
            .into_iter()
            .map(|entry| Self::normalize_identity(&entry))
            .filter(|entry| !entry.is_empty())
            .collect()
    }

    /// Re-read the on-disk configuration without the environment overlay, so a
    /// write-back persists only what the file already held plus the new value.
    ///
    /// The directory is the one this process resolved, not `$HOME`: this path
    /// ends in `config.save()`, so anchoring it on the home directory made a run
    /// scoped with `--config-dir` write a newly paired identity into the
    /// operator's default configuration instead of its own.
    async fn load_config_without_env() -> anyhow::Result<Config> {
        let openprx_dir = match crate::config::process_config_dir() {
            Some(dir) => dir,
            None => crate::config::default_openprx_dir().context("Could not find home directory")?,
        };
        let config_path = openprx_dir.join("config.toml");

        let contents = fs::read_to_string(&config_path)
            .await
            .with_context(|| format!("Failed to read config file: {}", config_path.display()))?;
        let mut config: Config = toml::from_str(&contents)
            .context("Failed to parse config.toml — check [channels.telegram] section for syntax errors")?;
        config.config_path = config_path;
        config.workspace_dir = openprx_dir.join("workspace");
        Ok(config)
    }

    async fn persist_allowed_identity(&self, identity: &str) -> anyhow::Result<()> {
        let mut config = Self::load_config_without_env().await?;
        let Some(telegram) = config.channels_config.telegram.as_mut() else {
            anyhow::bail!(
                "Missing [channels.telegram] section in config.toml. \
                Add bot_token and allowed_users under [channels.telegram], \
                or run `prx init --channels-only` to configure interactively"
            );
        };

        let normalized = Self::normalize_identity(identity);
        if normalized.is_empty() {
            anyhow::bail!("Cannot persist empty Telegram identity");
        }

        if !telegram.allowed_users.iter().any(|u| u == &normalized) {
            telegram.allowed_users.push(normalized);
            config
                .save()
                .await
                .context("Failed to persist Telegram allowlist to config.toml")?;
        }

        Ok(())
    }

    fn add_allowed_identity_runtime(&self, identity: &str) {
        let normalized = Self::normalize_identity(identity);
        if normalized.is_empty() {
            return;
        }
        {
            let mut users = self.allowed_users.write();
            if !users.iter().any(|u| u == &normalized) {
                users.push(normalized);
            }
        }
    }

    fn extract_bind_code(text: &str) -> Option<&str> {
        let mut parts = text.split_whitespace();
        let command = parts.next()?;
        let base_command = command.split('@').next().unwrap_or(command);
        if base_command != TELEGRAM_BIND_COMMAND {
            return None;
        }
        parts.next().map(str::trim).filter(|code| !code.is_empty())
    }

    fn pairing_code_active(&self) -> bool {
        self.pairing.as_ref().and_then(PairingGuard::pairing_code).is_some()
    }

    fn api_url(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.api_base, self.bot_token)
    }

    /// The one place text that came back from a Bot API call is made safe to
    /// log or return: every occurrence of this channel's bot token is replaced
    /// and the text is cut to a bounded length.
    ///
    /// The request URL carries the token in its path, so a response body or an
    /// error from Telegram or from a proxy in between may echo it. The token
    /// is replaced before the cut, so a cut can never leave part of it behind.
    fn sanitize_diagnostic(&self, text: &str) -> String {
        sanitize_diagnostic(&self.bot_token, text)
    }

    /// Turn a failed Bot API request or response read into an error that is
    /// safe to log or return: the request URL is dropped, the causes are
    /// kept as text, and the result goes through `sanitize_diagnostic`.
    fn transport_error(&self, error: reqwest::Error) -> anyhow::Error {
        transport_error(&self.bot_token, error)
    }

    /// Read the body of a Bot API response for diagnostics only, through
    /// `sanitize_diagnostic`.
    async fn response_diagnostic(&self, response: reqwest::Response) -> String {
        match response.text().await {
            Ok(body) => self.sanitize_diagnostic(&body),
            Err(error) => format!("<response body unreadable: {}>", self.transport_error(error)),
        }
    }

    /// The `description` of a Bot API error object, safe to log.
    fn api_error_description(&self, data: &serde_json::Value) -> String {
        let description = data
            .get("description")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown Telegram API error");
        self.sanitize_diagnostic(description)
    }

    /// One `getUpdates` long poll. Its errors are safe to log.
    async fn fetch_updates(&self, offset: i64) -> anyhow::Result<serde_json::Value> {
        let body = serde_json::json!({
            "offset": offset,
            "timeout": TELEGRAM_LONG_POLL_TIMEOUT_SECS,
            "allowed_updates": ["message"]
        });
        let resp = self
            .http_client()
            .post(self.api_url("getUpdates"))
            .json(&body)
            .send()
            .await
            .map_err(|e| self.transport_error(e).context("Telegram poll error"))?;
        resp.json()
            .await
            .map_err(|e| self.transport_error(e).context("Telegram parse error"))
    }

    /// One `getMe` call: whether the Bot API answered with success. Its
    /// errors are safe to log.
    async fn probe_health(&self) -> anyhow::Result<bool> {
        let resp = self
            .http_client()
            .get(self.api_url("getMe"))
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;
        Ok(resp.status().is_success())
    }

    async fn fetch_bot_username(&self) -> anyhow::Result<String> {
        let resp = self
            .http_client()
            .get(self.api_url("getMe"))
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            anyhow::bail!("Failed to fetch bot info: {}", resp.status());
        }

        let data: serde_json::Value = resp.json().await.map_err(|e| self.transport_error(e))?;
        let username = data
            .get("result")
            .and_then(|r| r.get("username"))
            .and_then(|u| u.as_str())
            .context("Bot username not found in response")?;

        Ok(username.to_string())
    }

    async fn get_bot_username(&self) -> Option<String> {
        {
            let cache = self.bot_username.lock();
            if let Some(ref username) = *cache {
                return Some(username.clone());
            }
        }

        match self.fetch_bot_username().await {
            Ok(username) => {
                let mut cache = self.bot_username.lock();
                *cache = Some(username.clone());
                Some(username)
            }
            Err(e) => {
                tracing::warn!("Failed to fetch bot username: {e}");
                None
            }
        }
    }

    const fn is_telegram_username_char(ch: char) -> bool {
        ch.is_ascii_alphanumeric() || ch == '_'
    }

    fn find_bot_mention_spans(text: &str, bot_username: &str) -> Vec<(usize, usize)> {
        let bot_username = bot_username.trim_start_matches('@');
        if bot_username.is_empty() {
            return Vec::new();
        }

        let mut spans = Vec::new();

        for (at_idx, ch) in text.char_indices() {
            if ch != '@' {
                continue;
            }

            if at_idx > 0 {
                let prev = text[..at_idx].chars().next_back().unwrap_or(' ');
                if Self::is_telegram_username_char(prev) {
                    continue;
                }
            }

            let username_start = at_idx + 1;
            let mut username_end = username_start;

            for (rel_idx, candidate_ch) in text[username_start..].char_indices() {
                if Self::is_telegram_username_char(candidate_ch) {
                    username_end = username_start + rel_idx + candidate_ch.len_utf8();
                } else {
                    break;
                }
            }

            if username_end == username_start {
                continue;
            }

            let mention_username = &text[username_start..username_end];
            if mention_username.eq_ignore_ascii_case(bot_username) {
                spans.push((at_idx, username_end));
            }
        }

        spans
    }

    fn contains_bot_mention(text: &str, bot_username: &str) -> bool {
        !Self::find_bot_mention_spans(text, bot_username).is_empty()
    }

    fn normalize_incoming_content(text: &str, bot_username: &str) -> Option<String> {
        let spans = Self::find_bot_mention_spans(text, bot_username);
        if spans.is_empty() {
            let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
            return (!normalized.is_empty()).then_some(normalized);
        }

        let mut normalized = String::with_capacity(text.len());
        let mut cursor = 0;
        for (start, end) in spans {
            normalized.push_str(&text[cursor..start]);
            cursor = end;
        }
        normalized.push_str(&text[cursor..]);

        let normalized = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
        (!normalized.is_empty()).then_some(normalized)
    }

    #[cfg(test)]
    fn is_group_message(message: &serde_json::Value) -> bool {
        message
            .get("chat")
            .and_then(|c| c.get("type"))
            .and_then(|t| t.as_str())
            .map(|t| t == "group" || t == "supergroup")
            .unwrap_or(false)
    }

    fn is_user_allowed(&self, username: &str) -> bool {
        let identity = Self::normalize_identity(username);
        self.allowed_users.read().iter().any(|u| u == "*" || u == &identity)
    }

    fn is_any_user_allowed<'a, I>(&self, identities: I) -> bool
    where
        I: IntoIterator<Item = &'a str>,
    {
        identities.into_iter().any(|id| self.is_user_allowed(id))
    }

    async fn handle_unauthorized_message(&self, update: &serde_json::Value) {
        let Some(message) = update.get("message") else {
            return;
        };

        let Some(text) = message.get("text").and_then(serde_json::Value::as_str) else {
            return;
        };

        let username_opt = message
            .get("from")
            .and_then(|from| from.get("username"))
            .and_then(serde_json::Value::as_str);
        let username = username_opt.unwrap_or("unknown");
        let normalized_username = Self::normalize_identity(username);

        let sender_id = message
            .get("from")
            .and_then(|from| from.get("id"))
            .and_then(serde_json::Value::as_i64);
        let sender_id_str = sender_id.map(|id| id.to_string());
        let normalized_sender_id = sender_id_str.as_deref().map(Self::normalize_identity);

        let chat_id = message
            .get("chat")
            .and_then(|chat| chat.get("id"))
            .and_then(serde_json::Value::as_i64)
            .map(|id| id.to_string());

        let Some(chat_id) = chat_id else {
            tracing::warn!("Telegram: missing chat_id in message, skipping");
            return;
        };

        let mut identities = vec![normalized_username.as_str()];
        if let Some(ref id) = normalized_sender_id {
            identities.push(id.as_str());
        }

        if self.is_any_user_allowed(identities.iter().copied()) {
            return;
        }

        if let Some(code) = Self::extract_bind_code(text) {
            if let Some(pairing) = self.pairing.as_ref() {
                match pairing.try_pair(code, &chat_id).await {
                    Ok(Some(_token)) => {
                        let bind_identity = normalized_sender_id.clone().or_else(|| {
                            if normalized_username.is_empty() || normalized_username == "unknown" {
                                None
                            } else {
                                Some(normalized_username.clone())
                            }
                        });

                        if let Some(identity) = bind_identity {
                            self.add_allowed_identity_runtime(&identity);
                            match self.persist_allowed_identity(&identity).await {
                                Ok(()) => {
                                    let _ = self
                                        .send(&SendMessage::new(
                                            "✅ Telegram account bound successfully. You can talk to OpenPRX now.",
                                            &chat_id,
                                        ))
                                        .await;
                                    tracing::info!("Telegram: paired and allowlisted identity={identity}");
                                }
                                Err(e) => {
                                    tracing::error!("Telegram: failed to persist allowlist after bind: {e}");
                                    let _ = self
                                        .send(&SendMessage::new(
                                            "⚠️ Bound for this runtime, but failed to persist config. Access may be lost after restart; check config file permissions.",
                                            &chat_id,
                                        ))
                                        .await;
                                }
                            }
                        } else {
                            let _ = self
                                .send(&SendMessage::new(
                                    "❌ Could not identify your Telegram account. Ensure your account has a username or stable user ID, then retry.",
                                    &chat_id,
                                ))
                                .await;
                        }
                    }
                    Ok(None) => {
                        let _ = self
                            .send(&SendMessage::new(
                                "❌ Invalid binding code. Ask operator for the latest code and retry.",
                                &chat_id,
                            ))
                            .await;
                    }
                    Err(lockout_secs) => {
                        let _ = self
                            .send(&SendMessage::new(
                                format!("⏳ Too many invalid attempts. Retry in {lockout_secs}s."),
                                &chat_id,
                            ))
                            .await;
                    }
                }
            } else {
                let _ = self
                    .send(&SendMessage::new(
                        "ℹ️ Telegram pairing is not active. Ask operator to add your user ID to channels.telegram.allowed_users in config.toml.",
                        &chat_id,
                    ))
                    .await;
            }
            return;
        }

        tracing::warn!(
            "Telegram: ignoring message from unauthorized user: username={username}, sender_id={}. \
Allowlist Telegram username (without '@') or numeric user ID.",
            sender_id_str.as_deref().unwrap_or("unknown")
        );

        let suggested_identity = normalized_sender_id
            .clone()
            .or_else(|| {
                if normalized_username.is_empty() || normalized_username == "unknown" {
                    None
                } else {
                    Some(normalized_username.clone())
                }
            })
            .unwrap_or_else(|| "YOUR_TELEGRAM_ID".to_string());

        let _ = self
            .send(&SendMessage::new(
                format!(
                    "🔐 This bot requires operator approval.\n\nCopy this command to operator terminal:\n`prx channel bind-telegram {suggested_identity}`\n\nAfter operator runs it, send your message again."
                ),
                &chat_id,
            ))
            .await;

        if self.pairing_code_active() {
            let _ = self
                .send(&SendMessage::new(
                    "ℹ️ If operator provides a one-time pairing code, you can also run `/bind <code>`.",
                    &chat_id,
                ))
                .await;
        }
    }

    fn parse_update_message(&self, update: &serde_json::Value) -> Option<ChannelMessage> {
        let message = update.get("message")?;

        let text = message.get("text").and_then(serde_json::Value::as_str)?;

        let username = message
            .get("from")
            .and_then(|from| from.get("username"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let sender_display = message
            .get("from")
            .and_then(|from| from.get("first_name"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| (username != "unknown").then(|| username.clone()));

        let sender_id = message
            .get("from")
            .and_then(|from| from.get("id"))
            .and_then(serde_json::Value::as_i64)
            .map(|id| id.to_string());

        // Authoritative platform flag: Telegram marks bot accounts via `from.is_bot`.
        // Surfaced centrally to exclude bot senders from proactive smart replies
        // (anti bot-to-bot loop), mirroring Discord's `author.bot` handling.
        let sender_is_bot = message
            .get("from")
            .and_then(|from| from.get("is_bot"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);

        let sender_identity = if username == "unknown" {
            sender_id.clone().unwrap_or_else(|| "unknown".to_string())
        } else {
            username.clone()
        };

        let mut identities = vec![username.as_str()];
        if let Some(id) = sender_id.as_deref() {
            identities.push(id);
        }

        if !self.is_any_user_allowed(identities.iter().copied()) {
            return None;
        }

        let chat_type = message
            .get("chat")
            .and_then(|chat| chat.get("type"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("private");
        let chat_kind = match chat_type {
            "group" | "supergroup" | "channel" => ChatKind::Group,
            _ => ChatKind::Dm,
        };
        let chat_title = message
            .get("chat")
            .and_then(|chat| chat.get("title"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let is_group = chat_kind.is_group_like();
        // Compute whether the bot is @-mentioned (used for both the legacy drop
        // gate and the smart-mode passthrough hint).
        let bot_mentioned = {
            let bot_username = self.bot_username.lock();
            bot_username
                .as_ref()
                .is_some_and(|name| Self::contains_bot_mention(text, name))
        };
        // FIX #3: drive the channel-layer drop/strip from the RESOLVED group reply
        // mode (`self.group_reply_mode`, already `resolve(explicit, mention_only)`
        // at construction), not the raw `mention_only` flag — so an explicit
        // `group_reply_mode` is honored:
        //   Off         => receive everything (never drop, like legacy mention_only=false)
        //   MentionOnly => drop non-@ group messages (legacy mention_only=true)
        //   Smart       => pass everything through to the central pipeline
        let mode = self.group_reply_mode;
        let mention_only_drop = matches!(mode, crate::config::GroupReplyMode::MentionOnly);
        // Legacy drop gate, now keyed on the resolved MentionOnly mode. In Off/Smart
        // every group message flows through (Smart is tagged for central decision).
        if mention_only_drop && is_group {
            let bot_username = self.bot_username.lock();
            if let Some(ref bot_username) = *bot_username {
                if !Self::contains_bot_mention(text, bot_username) {
                    return None;
                }
            } else {
                return None;
            }
        }

        let chat_id = message
            .get("chat")
            .and_then(|chat| chat.get("id"))
            .and_then(serde_json::Value::as_i64)
            .map(|id| id.to_string())?;

        let message_id = message
            .get("message_id")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);

        // Extract thread/topic ID for forum support
        let thread_id = message
            .get("message_thread_id")
            .and_then(serde_json::Value::as_i64)
            .map(|id| id.to_string());

        // reply_target: chat_id or chat_id:thread_id format
        let reply_target = thread_id.map_or_else(|| chat_id.clone(), |tid| format!("{}:{}", chat_id, tid));

        // In smart mode keep the raw text (don't strip the mention) so the model
        // sees the full message; the central pipeline uses the `mentioned` hint
        // instead of re-parsing. Resolved MentionOnly keeps stripping as before.
        // Off receives the raw text untouched (no strip).
        let content = if mention_only_drop && is_group {
            let bot_username = self.bot_username.lock();
            let bot_username = bot_username.as_ref()?;
            Self::normalize_incoming_content(text, bot_username)?
        } else {
            text.to_string()
        };
        let content = if is_group {
            let display = sender_display.as_deref().unwrap_or(sender_identity.as_str());
            format!("[Telegram Group] {display}: {content}")
        } else {
            content
        };

        Some(ChannelMessage {
            id: format!("telegram_{chat_id}_{message_id}"),
            sender: sender_identity,
            reply_target,
            content,
            channel: "telegram".to_string(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            thread_ts: None,
            chat_kind,
            chat_title,
            sender_display,
            mentioned_uuids: vec![],
            // Smart-mode hints (only consulted centrally in smart mode).
            mentioned: bot_mentioned,
            is_group_hint: is_group,
            sender_is_bot,
        })
    }

    async fn send_text_chunks(&self, message: &str, chat_id: &str, thread_id: Option<&str>) -> anyhow::Result<()> {
        let chunks = split_message_for_telegram(message);

        for (index, chunk) in chunks.iter().enumerate() {
            let text = if chunks.len() > 1 {
                if index == 0 {
                    format!("{chunk}\n\n(continues...)")
                } else if index == chunks.len() - 1 {
                    format!("(continued)\n\n{chunk}")
                } else {
                    format!("(continued)\n\n{chunk}\n\n(continues...)")
                }
            } else {
                chunk.to_string()
            };

            let mut markdown_body = serde_json::json!({
                "chat_id": chat_id,
                "text": text,
                "parse_mode": "Markdown"
            });

            // Add message_thread_id for forum topic support
            if let Some(tid) = thread_id {
                if let Some(m) = markdown_body.as_object_mut() {
                    m.insert(
                        "message_thread_id".to_string(),
                        serde_json::Value::String(tid.to_string()),
                    );
                }
            }

            let markdown_resp = self
                .http_client()
                .post(self.api_url("sendMessage"))
                .json(&markdown_body)
                .send()
                .await
                .map_err(|e| self.transport_error(e))?;

            if markdown_resp.status().is_success() {
                if index < chunks.len() - 1 {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                continue;
            }

            let markdown_status = markdown_resp.status();
            let markdown_err = self.response_diagnostic(markdown_resp).await;
            tracing::warn!(
                status = ?markdown_status,
                "Telegram sendMessage with Markdown failed; retrying without parse_mode"
            );

            let mut plain_body = serde_json::json!({
                "chat_id": chat_id,
                "text": text,
            });

            // Add message_thread_id for forum topic support
            if let Some(tid) = thread_id {
                if let Some(m) = plain_body.as_object_mut() {
                    m.insert(
                        "message_thread_id".to_string(),
                        serde_json::Value::String(tid.to_string()),
                    );
                }
            }
            let plain_resp = self
                .http_client()
                .post(self.api_url("sendMessage"))
                .json(&plain_body)
                .send()
                .await
                .map_err(|e| self.transport_error(e))?;

            if !plain_resp.status().is_success() {
                let plain_status = plain_resp.status();
                let plain_err = self.response_diagnostic(plain_resp).await;
                anyhow::bail!(
                    "Telegram sendMessage failed (markdown {}: {}; plain {}: {})",
                    markdown_status,
                    markdown_err,
                    plain_status,
                    plain_err
                );
            }

            if index < chunks.len() - 1 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }

        Ok(())
    }

    async fn send_media_by_url(
        &self,
        method: &str,
        media_field: &str,
        chat_id: &str,
        thread_id: Option<&str>,
        url: &str,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut body = serde_json::json!({
            "chat_id": chat_id,
        });
        if let Some(m) = body.as_object_mut() {
            m.insert(media_field.to_string(), serde_json::Value::String(url.to_string()));
            if let Some(tid) = thread_id {
                m.insert(
                    "message_thread_id".to_string(),
                    serde_json::Value::String(tid.to_string()),
                );
            }
            if let Some(cap) = caption {
                m.insert("caption".to_string(), serde_json::Value::String(cap.to_string()));
            }
        }

        let resp = self
            .http_client()
            .post(self.api_url(method))
            .json(&body)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            let err = self.response_diagnostic(resp).await;
            anyhow::bail!("Telegram {method} by URL failed: {err}");
        }

        tracing::info!("Telegram {method} sent to {chat_id}: {}", loggable_media_url(url));
        Ok(())
    }

    /// Re-check a local attachment's kind against its actual bytes.
    ///
    /// A file name is a weak signal — `.jfif` photos, extension-less downloads
    /// and outright wrong suffixes all occur — so the header decides. An
    /// explicit `Document` choice is honoured: asking for a file to be sent
    /// uncompressed is intent, not a mistake.
    async fn refine_kind_from_content(path: &Path, declared: TelegramAttachmentKind) -> TelegramAttachmentKind {
        if declared == TelegramAttachmentKind::Document {
            return declared;
        }
        let header = match read_attachment_header(path).await {
            Some(header) => header,
            None => return declared,
        };
        let hint = crate::media::TypeHint::new().with_optional_file_name(path.to_str());
        let resolved = crate::media::type_id::resolve(&hint, &header);
        if resolved.category == declared.category() {
            return declared;
        }
        match TelegramAttachmentKind::from_category(resolved.category) {
            Some(detected) => {
                tracing::warn!(
                    path = %path.display(),
                    declared = ?declared,
                    detected = ?detected,
                    extension = %resolved.extension,
                    "Telegram: attachment content does not match its name, sending it as the detected kind"
                );
                detected
            }
            None => declared,
        }
    }

    async fn send_attachment(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        attachment: &TelegramAttachment,
    ) -> anyhow::Result<()> {
        let target = attachment.target.trim();

        if is_http_url(target) {
            return match attachment.kind {
                TelegramAttachmentKind::Image => self.send_photo_by_url(chat_id, thread_id, target, None).await,
                TelegramAttachmentKind::Document => self.send_document_by_url(chat_id, thread_id, target, None).await,
                TelegramAttachmentKind::Video => self.send_video_by_url(chat_id, thread_id, target, None).await,
                TelegramAttachmentKind::Audio => self.send_audio_by_url(chat_id, thread_id, target, None).await,
                TelegramAttachmentKind::Voice => self.send_voice_by_url(chat_id, thread_id, target, None).await,
            };
        }

        let path = Path::new(target);
        if !path.exists() {
            anyhow::bail!("Telegram attachment path not found: {target}");
        }

        let kind = Self::refine_kind_from_content(path, attachment.kind).await;

        match kind {
            TelegramAttachmentKind::Image => self.send_photo(chat_id, thread_id, path, None).await,
            TelegramAttachmentKind::Document => self.send_document(chat_id, thread_id, path, None).await,
            TelegramAttachmentKind::Video => self.send_video(chat_id, thread_id, path, None).await,
            TelegramAttachmentKind::Audio => self.send_audio(chat_id, thread_id, path, None).await,
            TelegramAttachmentKind::Voice => self.send_voice(chat_id, thread_id, path, None).await,
        }
    }

    /// Send a document/file to a Telegram chat
    pub async fn send_document(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_path: &Path,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        let file_name = file_path.file_name().and_then(|n| n.to_str()).unwrap_or("file");

        let file_bytes = tokio::fs::read(file_path).await?;
        let part = Part::bytes(file_bytes).file_name(file_name.to_string());

        let mut form = Form::new().text("chat_id", chat_id.to_string()).part("document", part);

        if let Some(tid) = thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }

        if let Some(cap) = caption {
            form = form.text("caption", cap.to_string());
        }

        let resp = self
            .http_client()
            .post(self.api_url("sendDocument"))
            .multipart(form)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            let err = self.response_diagnostic(resp).await;
            anyhow::bail!("Telegram sendDocument failed: {err}");
        }

        tracing::info!("Telegram document sent to {chat_id}: {file_name}");
        Ok(())
    }

    /// Send a document from bytes (in-memory) to a Telegram chat
    pub async fn send_document_bytes(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_bytes: Vec<u8>,
        file_name: &str,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        let part = Part::bytes(file_bytes).file_name(file_name.to_string());

        let mut form = Form::new().text("chat_id", chat_id.to_string()).part("document", part);

        if let Some(tid) = thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }

        if let Some(cap) = caption {
            form = form.text("caption", cap.to_string());
        }

        let resp = self
            .http_client()
            .post(self.api_url("sendDocument"))
            .multipart(form)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            let err = self.response_diagnostic(resp).await;
            anyhow::bail!("Telegram sendDocument failed: {err}");
        }

        tracing::info!("Telegram document sent to {chat_id}: {file_name}");
        Ok(())
    }

    /// Send a photo to a Telegram chat
    pub async fn send_photo(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_path: &Path,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        let file_name = file_path.file_name().and_then(|n| n.to_str()).unwrap_or("photo.jpg");

        let file_bytes = tokio::fs::read(file_path).await?;
        let part = Part::bytes(file_bytes).file_name(file_name.to_string());

        let mut form = Form::new().text("chat_id", chat_id.to_string()).part("photo", part);

        if let Some(tid) = thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }

        if let Some(cap) = caption {
            form = form.text("caption", cap.to_string());
        }

        let resp = self
            .http_client()
            .post(self.api_url("sendPhoto"))
            .multipart(form)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            let err = self.response_diagnostic(resp).await;
            anyhow::bail!("Telegram sendPhoto failed: {err}");
        }

        tracing::info!("Telegram photo sent to {chat_id}: {file_name}");
        Ok(())
    }

    /// Send a photo from bytes (in-memory) to a Telegram chat
    pub async fn send_photo_bytes(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_bytes: Vec<u8>,
        file_name: &str,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        let part = Part::bytes(file_bytes).file_name(file_name.to_string());

        let mut form = Form::new().text("chat_id", chat_id.to_string()).part("photo", part);

        if let Some(tid) = thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }

        if let Some(cap) = caption {
            form = form.text("caption", cap.to_string());
        }

        let resp = self
            .http_client()
            .post(self.api_url("sendPhoto"))
            .multipart(form)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            let err = self.response_diagnostic(resp).await;
            anyhow::bail!("Telegram sendPhoto failed: {err}");
        }

        tracing::info!("Telegram photo sent to {chat_id}: {file_name}");
        Ok(())
    }

    /// Send a video to a Telegram chat
    pub async fn send_video(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_path: &Path,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        let file_name = file_path.file_name().and_then(|n| n.to_str()).unwrap_or("video.mp4");

        let file_bytes = tokio::fs::read(file_path).await?;
        let part = Part::bytes(file_bytes).file_name(file_name.to_string());

        let mut form = Form::new().text("chat_id", chat_id.to_string()).part("video", part);

        if let Some(tid) = thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }

        if let Some(cap) = caption {
            form = form.text("caption", cap.to_string());
        }

        let resp = self
            .http_client()
            .post(self.api_url("sendVideo"))
            .multipart(form)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            let err = self.response_diagnostic(resp).await;
            anyhow::bail!("Telegram sendVideo failed: {err}");
        }

        tracing::info!("Telegram video sent to {chat_id}: {file_name}");
        Ok(())
    }

    /// Send an audio file to a Telegram chat
    pub async fn send_audio(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_path: &Path,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        let file_name = file_path.file_name().and_then(|n| n.to_str()).unwrap_or("audio.mp3");

        let file_bytes = tokio::fs::read(file_path).await?;
        let part = Part::bytes(file_bytes).file_name(file_name.to_string());

        let mut form = Form::new().text("chat_id", chat_id.to_string()).part("audio", part);

        if let Some(tid) = thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }

        if let Some(cap) = caption {
            form = form.text("caption", cap.to_string());
        }

        let resp = self
            .http_client()
            .post(self.api_url("sendAudio"))
            .multipart(form)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            let err = self.response_diagnostic(resp).await;
            anyhow::bail!("Telegram sendAudio failed: {err}");
        }

        tracing::info!("Telegram audio sent to {chat_id}: {file_name}");
        Ok(())
    }

    /// Send a voice message to a Telegram chat
    pub async fn send_voice(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        file_path: &Path,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        let file_name = file_path.file_name().and_then(|n| n.to_str()).unwrap_or("voice.ogg");

        let file_bytes = tokio::fs::read(file_path).await?;
        let part = Part::bytes(file_bytes).file_name(file_name.to_string());

        let mut form = Form::new().text("chat_id", chat_id.to_string()).part("voice", part);

        if let Some(tid) = thread_id {
            form = form.text("message_thread_id", tid.to_string());
        }

        if let Some(cap) = caption {
            form = form.text("caption", cap.to_string());
        }

        let resp = self
            .http_client()
            .post(self.api_url("sendVoice"))
            .multipart(form)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            let err = self.response_diagnostic(resp).await;
            anyhow::bail!("Telegram sendVoice failed: {err}");
        }

        tracing::info!("Telegram voice sent to {chat_id}: {file_name}");
        Ok(())
    }

    /// Send a file by URL (Telegram will download it)
    pub async fn send_document_by_url(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        url: &str,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut body = serde_json::json!({
            "chat_id": chat_id,
            "document": url
        });

        if let Some(m) = body.as_object_mut() {
            if let Some(tid) = thread_id {
                m.insert(
                    "message_thread_id".to_string(),
                    serde_json::Value::String(tid.to_string()),
                );
            }
            if let Some(cap) = caption {
                m.insert("caption".to_string(), serde_json::Value::String(cap.to_string()));
            }
        }

        let resp = self
            .http_client()
            .post(self.api_url("sendDocument"))
            .json(&body)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            let err = self.response_diagnostic(resp).await;
            anyhow::bail!("Telegram sendDocument by URL failed: {err}");
        }

        tracing::info!("Telegram document (URL) sent to {chat_id}: {}", loggable_media_url(url));
        Ok(())
    }

    /// Send a photo by URL (Telegram will download it)
    pub async fn send_photo_by_url(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        url: &str,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut body = serde_json::json!({
            "chat_id": chat_id,
            "photo": url
        });

        if let Some(m) = body.as_object_mut() {
            if let Some(tid) = thread_id {
                m.insert(
                    "message_thread_id".to_string(),
                    serde_json::Value::String(tid.to_string()),
                );
            }
            if let Some(cap) = caption {
                m.insert("caption".to_string(), serde_json::Value::String(cap.to_string()));
            }
        }

        let resp = self
            .http_client()
            .post(self.api_url("sendPhoto"))
            .json(&body)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            let err = self.response_diagnostic(resp).await;
            anyhow::bail!("Telegram sendPhoto by URL failed: {err}");
        }

        tracing::info!("Telegram photo (URL) sent to {chat_id}: {}", loggable_media_url(url));
        Ok(())
    }

    /// Send a video by URL (Telegram will download it)
    pub async fn send_video_by_url(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        url: &str,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        self.send_media_by_url("sendVideo", "video", chat_id, thread_id, url, caption)
            .await
    }

    /// Send an audio file by URL (Telegram will download it)
    pub async fn send_audio_by_url(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        url: &str,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        self.send_media_by_url("sendAudio", "audio", chat_id, thread_id, url, caption)
            .await
    }

    /// Send a voice message by URL (Telegram will download it)
    pub async fn send_voice_by_url(
        &self,
        chat_id: &str,
        thread_id: Option<&str>,
        url: &str,
        caption: Option<&str>,
    ) -> anyhow::Result<()> {
        self.send_media_by_url("sendVoice", "voice", chat_id, thread_id, url, caption)
            .await
    }
}

#[async_trait]
impl Channel for TelegramChannel {
    fn name(&self) -> &str {
        "telegram"
    }

    /// Telegram reads attachments far more liberally than the shared marker
    /// regex does — case-insensitive kinds, the `PHOTO`/`FILE` aliases, and a
    /// bare path with no marker at all — so it must answer this itself.
    fn outbound_attachment(&self, text: &str) -> Option<OutboundAttachment> {
        parsed_outbound_attachment(text)
    }

    /// One `getUpdates` round-trip per long-poll window, plus slack.
    ///
    /// Report-only (see `channels::activity`): exceeding it must never abort or
    /// restart the poll, it only makes a wedged listener visible.
    fn liveness_expectation(&self) -> crate::channels::activity::LivenessModel {
        crate::channels::activity::LivenessModel::Bounded(std::time::Duration::from_secs(
            TELEGRAM_LONG_POLL_TIMEOUT_SECS + TELEGRAM_LONG_POLL_GRACE_SECS,
        ))
    }

    fn bot_identity(&self) -> Option<String> {
        self.bot_username
            .lock()
            .as_ref()
            .map(|username| username.trim_start_matches('@'))
            .filter(|username| !username.is_empty())
            .map(|username| format!("@{username}"))
    }

    fn supports_draft_updates(&self) -> bool {
        self.stream_mode != StreamMode::Off
    }

    async fn send_draft(&self, message: &SendMessage) -> anyhow::Result<Option<String>> {
        if self.stream_mode == StreamMode::Off {
            return Ok(None);
        }

        let (chat_id, thread_id) = Self::parse_reply_target(&message.recipient);
        let initial_text = if message.content.is_empty() {
            "...".to_string()
        } else {
            message.content.clone()
        };

        let mut body = serde_json::json!({
            "chat_id": chat_id,
            "text": initial_text,
        });
        if let Some(tid) = thread_id {
            if let Some(m) = body.as_object_mut() {
                m.insert("message_thread_id".to_string(), serde_json::Value::String(tid));
            }
        }

        let resp = self
            .client
            .post(self.api_url("sendMessage"))
            .json(&body)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !resp.status().is_success() {
            let err = self.response_diagnostic(resp).await;
            anyhow::bail!("Telegram sendMessage (draft) failed: {err}");
        }

        let resp_json: serde_json::Value = resp.json().await.map_err(|e| self.transport_error(e))?;
        let message_id = resp_json
            .get("result")
            .and_then(|r| r.get("message_id"))
            .and_then(|id| id.as_i64())
            .map(|id| id.to_string());

        self.last_draft_edit
            .lock()
            .insert(chat_id.to_string(), std::time::Instant::now());

        Ok(message_id)
    }

    async fn update_draft(&self, recipient: &str, message_id: &str, text: &str) -> anyhow::Result<()> {
        let (chat_id, _) = Self::parse_reply_target(recipient);

        // Rate-limit edits per chat
        {
            let last_edits = self.last_draft_edit.lock();
            if let Some(last_time) = last_edits.get(&chat_id) {
                let elapsed = u64::try_from(last_time.elapsed().as_millis()).unwrap_or(u64::MAX);
                if elapsed < self.draft_update_interval_ms {
                    return Ok(());
                }
            }
        }

        // Truncate to Telegram limit for mid-stream edits (UTF-8 safe)
        let display_text = if text.len() > TELEGRAM_MAX_MESSAGE_LENGTH {
            let mut end = 0;
            for (idx, ch) in text.char_indices() {
                let next = idx + ch.len_utf8();
                if next > TELEGRAM_MAX_MESSAGE_LENGTH {
                    break;
                }
                end = next;
            }
            &text[..end]
        } else {
            text
        };

        let message_id_parsed = match message_id.parse::<i64>() {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!("Invalid Telegram message_id '{message_id}': {e}");
                return Ok(());
            }
        };

        let body = serde_json::json!({
            "chat_id": chat_id,
            "message_id": message_id_parsed,
            "text": display_text,
        });

        let resp = self
            .client
            .post(self.api_url("editMessageText"))
            .json(&body)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if resp.status().is_success() {
            self.last_draft_edit
                .lock()
                .insert(chat_id.clone(), std::time::Instant::now());
        } else {
            let status = resp.status();
            let err = self.response_diagnostic(resp).await;
            tracing::debug!("Telegram editMessageText failed ({status}): {err}");
        }

        Ok(())
    }

    async fn finalize_draft(&self, recipient: &str, message_id: &str, text: &str) -> anyhow::Result<()> {
        let text = &strip_tool_call_tags(text);
        let (chat_id, thread_id) = Self::parse_reply_target(recipient);

        // Clean up rate-limit tracking for this chat
        self.last_draft_edit.lock().remove(&chat_id);

        // If text exceeds limit, delete draft and send as chunked messages
        if text.len() > TELEGRAM_MAX_MESSAGE_LENGTH {
            let msg_id = match message_id.parse::<i64>() {
                Ok(id) => id,
                Err(e) => {
                    tracing::warn!("Invalid Telegram message_id '{message_id}': {e}");
                    return self.send_text_chunks(text, &chat_id, thread_id.as_deref()).await;
                }
            };

            // Delete the draft
            let _ = self
                .client
                .post(self.api_url("deleteMessage"))
                .json(&serde_json::json!({
                    "chat_id": chat_id,
                    "message_id": msg_id,
                }))
                .send()
                .await
                .map_err(|error| self.transport_error(error));

            // Fall back to chunked send
            return self.send_text_chunks(text, &chat_id, thread_id.as_deref()).await;
        }

        let msg_id = match message_id.parse::<i64>() {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!("Invalid Telegram message_id '{message_id}': {e}");
                return self.send_text_chunks(text, &chat_id, thread_id.as_deref()).await;
            }
        };

        // Try editing with Markdown formatting
        let body = serde_json::json!({
            "chat_id": chat_id,
            "message_id": msg_id,
            "text": text,
            "parse_mode": "Markdown",
        });

        let resp = self
            .client
            .post(self.api_url("editMessageText"))
            .json(&body)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if resp.status().is_success() {
            return Ok(());
        }

        // Markdown failed — retry without parse_mode
        let plain_body = serde_json::json!({
            "chat_id": chat_id,
            "message_id": msg_id,
            "text": text,
        });

        let resp = self
            .client
            .post(self.api_url("editMessageText"))
            .json(&plain_body)
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if resp.status().is_success() {
            return Ok(());
        }

        // Edit failed entirely — fall back to new message
        tracing::warn!("Telegram finalize_draft edit failed; falling back to sendMessage");
        self.send_text_chunks(text, &chat_id, thread_id.as_deref()).await
    }

    async fn cancel_draft(&self, recipient: &str, message_id: &str) -> anyhow::Result<()> {
        let (chat_id, _) = Self::parse_reply_target(recipient);
        self.last_draft_edit.lock().remove(&chat_id);

        let message_id = match message_id.parse::<i64>() {
            Ok(id) => id,
            Err(e) => {
                tracing::debug!("Invalid Telegram draft message_id '{message_id}': {e}");
                return Ok(());
            }
        };

        let response = self
            .client
            .post(self.api_url("deleteMessage"))
            .json(&serde_json::json!({
                "chat_id": chat_id,
                "message_id": message_id,
            }))
            .send()
            .await
            .map_err(|e| self.transport_error(e))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = self.response_diagnostic(response).await;
            tracing::debug!("Telegram deleteMessage failed ({status}): {body}");
        }

        Ok(())
    }

    async fn send(&self, message: &SendMessage) -> anyhow::Result<()> {
        // Strip tool_call tags before processing to prevent Markdown parsing failures
        let content = strip_tool_call_tags(&message.content);

        // Parse recipient: "chat_id" or "chat_id:thread_id" format
        let (chat_id, thread_id) = match message.recipient.split_once(':') {
            Some((chat, thread)) => (chat, Some(thread)),
            None => (message.recipient.as_str(), None),
        };

        let (text_without_markers, attachments) = parse_attachment_markers(&content);

        if !attachments.is_empty() {
            if !text_without_markers.is_empty() {
                self.send_text_chunks(&text_without_markers, chat_id, thread_id).await?;
            }

            for attachment in &attachments {
                self.send_attachment(chat_id, thread_id, attachment).await?;
            }

            return Ok(());
        }

        if let Some(attachment) = parse_path_only_attachment(&content) {
            self.send_attachment(chat_id, thread_id, &attachment).await?;
            return Ok(());
        }

        self.send_text_chunks(&content, chat_id, thread_id).await
    }

    async fn listen(&self, tx: tokio::sync::mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        let mut offset: i64 = 0;

        // FIX #2: the bot username is required for @-mention detection both in
        // MentionOnly mode (channel-layer drop/strip) AND in Smart mode (the
        // `mentioned` hint that lets @ messages bypass the proactive cooldown and
        // always be answered). Prefetch it for either mode, otherwise the cache
        // stays empty under Smart + mention_only=false and every @ goes undetected.
        let needs_username = self.mention_only || self.group_reply_mode.is_smart();

        if needs_username {
            let _ = self.get_bot_username().await;
        }

        tracing::info!("Telegram channel listening for messages...");

        loop {
            if needs_username {
                let missing_username = self.bot_username.lock().is_none();
                if missing_username {
                    let _ = self.get_bot_username().await;
                }
            }

            let data = match self.fetch_updates(offset).await {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!("{e:#}");
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    continue;
                }
            };

            // The long poll came back — with or without updates. This, not the
            // arrival of a message, is the proof that the receive path lives.
            crate::channels::activity::record_upstream(self.name());

            let ok = data.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(true);
            if !ok {
                let error_code = data
                    .get("error_code")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or_default();
                let description = self.api_error_description(&data);

                if error_code == 409 {
                    tracing::warn!(
                        "Telegram polling conflict (409): {description}. \
Ensure only one `openprx` process is using this bot token."
                    );
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                } else {
                    tracing::warn!("Telegram getUpdates API error (code={}): {description}", error_code);
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
                continue;
            }

            if let Some(results) = data.get("result").and_then(serde_json::Value::as_array) {
                for update in results {
                    // Advance offset past this update
                    if let Some(uid) = update.get("update_id").and_then(serde_json::Value::as_i64) {
                        offset = uid + 1;
                    }

                    let Some(msg) = self.parse_update_message(update) else {
                        self.handle_unauthorized_message(update).await;
                        continue;
                    };
                    // Send "typing" indicator immediately when we receive a message
                    let typing_body = serde_json::json!({
                        "chat_id": &msg.reply_target,
                        "action": "typing"
                    });
                    let _ = self
                        .http_client()
                        .post(self.api_url("sendChatAction"))
                        .json(&typing_body)
                        .send()
                        .await
                        .map_err(|error| self.transport_error(error)); // Ignore errors for typing indicator

                    if tx.send(msg).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }

    async fn health_check(&self) -> bool {
        let timeout_duration = Duration::from_secs(5);

        match tokio::time::timeout(timeout_duration, self.probe_health()).await {
            Ok(Ok(healthy)) => healthy,
            Ok(Err(e)) => {
                tracing::debug!("Telegram health check failed: {e}");
                false
            }
            Err(_) => {
                tracing::debug!("Telegram health check timed out after 5s");
                false
            }
        }
    }

    async fn start_typing(&self, recipient: &str) -> anyhow::Result<()> {
        self.stop_typing(recipient).await?;

        let client = self.http_client();
        let url = self.api_url("sendChatAction");
        let bot_token = self.bot_token.clone();
        let chat_id = recipient.to_string();

        let handle = tokio::spawn(async move {
            loop {
                let body = serde_json::json!({
                    "chat_id": &chat_id,
                    "action": "typing"
                });
                let _ = client
                    .post(&url)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|error| transport_error(&bot_token, error));
                // Telegram typing indicator expires after 5s; refresh at 4s
                tokio::time::sleep(Duration::from_secs(4)).await;
            }
        });

        let mut guard = self.typing_handle.lock();
        *guard = Some(handle);

        Ok(())
    }

    async fn stop_typing(&self, _recipient: &str) -> anyhow::Result<()> {
        let mut guard = self.typing_handle.lock();
        if let Some(handle) = guard.take() {
            handle.abort();
        }
        Ok(())
    }
}

// Share the channel's diagnostic policy with the owned background typing task.
fn sanitize_diagnostic(bot_token: &str, text: &str) -> String {
    let redacted = if bot_token.is_empty() {
        std::borrow::Cow::Borrowed(text)
    } else {
        std::borrow::Cow::Owned(text.replace(bot_token, TELEGRAM_REDACTION_MARKER))
    };
    let mut chars = redacted.chars();
    let mut kept: String = chars.by_ref().take(TELEGRAM_DIAGNOSTIC_MAX_CHARS).collect();
    if chars.next().is_some() {
        kept.push_str(TELEGRAM_DIAGNOSTIC_TRUNCATED);
    }
    kept
}

fn transport_error(bot_token: &str, error: reqwest::Error) -> anyhow::Error {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut cause = std::error::Error::source(&error);
    while let Some(inner) = cause {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        cause = inner.source();
    }
    anyhow::anyhow!(sanitize_diagnostic(bot_token, &text))
}

#[cfg(test)]
mod tests;
