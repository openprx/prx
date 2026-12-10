//! Inbound Telegram Bot API `getUpdates` polling, mention/reply classification, and `/bind` pairing.

use super::TelegramChannel;
use crate::channels::activity::record_upstream;
use crate::channels::traits::{Channel, ChannelMessage, ChatKind, SendMessage};
use crate::config::GroupReplyMode;
use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

/// Server-side `getUpdates` long-poll hold duration in seconds.
pub(super) const LONG_POLL_WINDOW_SECS: u64 = 30;
/// Additional report-only liveness slack above [`LONG_POLL_WINDOW_SECS`].
pub(super) const LONG_POLL_LIVENESS_SLACK_SECS: u64 = 15;
pub(super) const BIND_SLASH_CMD: &str = "/bind";

#[derive(Debug, Deserialize)]
struct GetMeEnvelope {
    result: Option<GetMeAccount>,
}

#[derive(Debug, Deserialize)]
struct GetMeAccount {
    username: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TgUpdateItem {
    pub(super) message: Option<TgInboundMessage>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TgInboundMessage {
    pub(super) message_id: Option<i64>,
    pub(super) message_thread_id: Option<i64>,
    pub(super) text: Option<String>,
    pub(super) caption: Option<String>,
    pub(super) from: Option<TgSenderProfile>,
    pub(super) chat: Option<TgChatMetadata>,
    pub(super) reply_to_message: Option<Box<TgReplyTarget>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TgSenderProfile {
    pub(super) id: Option<i64>,
    #[serde(default)]
    pub(super) is_bot: bool,
    pub(super) first_name: Option<String>,
    pub(super) username: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TgChatMetadata {
    pub(super) id: Option<i64>,
    #[serde(rename = "type")]
    pub(super) chat_type: Option<String>,
    pub(super) title: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TgReplyTarget {
    pub(super) from: Option<TgSenderProfile>,
}

const fn is_handle_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// Locate byte ranges `(start, end)` of every word-bounded `@<bot_handle>` occurrence in `text`.
pub(super) fn locate_bot_handle_spans(text: &str, bot_handle: &str) -> Vec<(usize, usize)> {
    let target = bot_handle.trim().trim_start_matches('@');
    if target.is_empty() {
        return Vec::new();
    }

    let mut matches = Vec::new();
    for (at_pos, ch) in text.char_indices() {
        if ch != '@' {
            continue;
        }
        if at_pos > 0 {
            let preceded_by_word = text
                .get(..at_pos)
                .and_then(|prefix| prefix.chars().next_back())
                .is_some_and(is_handle_char);
            if preceded_by_word {
                continue;
            }
        }

        let name_start = at_pos + 1;
        let mut name_end = name_start;
        if let Some(after_at) = text.get(name_start..) {
            for (rel, candidate) in after_at.char_indices() {
                if is_handle_char(candidate) {
                    name_end = name_start + rel + candidate.len_utf8();
                } else {
                    break;
                }
            }
        }

        if name_end > name_start {
            if let Some(found) = text.get(name_start..name_end) {
                if found.eq_ignore_ascii_case(target) {
                    matches.push((at_pos, name_end));
                }
            }
        }
    }

    matches
}

/// Remove `@<bot_handle>` mentions from `text` and normalize whitespace runs to single spaces.
pub(super) fn strip_bot_handles_and_collapse(text: &str, bot_handle: &str) -> Option<String> {
    let spans = locate_bot_handle_spans(text, bot_handle);
    let raw_without_mentions = if spans.is_empty() {
        text.to_string()
    } else {
        let mut assembled = String::with_capacity(text.len());
        let mut cursor = 0;
        for (start, end) in spans {
            assembled.push_str(text.get(cursor..start).unwrap_or(""));
            cursor = end;
        }
        assembled.push_str(text.get(cursor..).unwrap_or(""));
        assembled
    };

    let collapsed = raw_without_mentions.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

/// Extract the one-time pairing token from `/bind <code>` or `/bind@bot_name <code>`.
pub(super) fn parse_bind_command_code(text: &str) -> Option<&str> {
    let mut tokens = text.split_whitespace();
    let head = tokens.next()?;
    let cmd = head.split('@').next().unwrap_or(head);
    if cmd != BIND_SLASH_CMD {
        return None;
    }
    tokens.next().map(str::trim).filter(|code| !code.is_empty())
}

fn reply_targets_bot(msg: &TgInboundMessage, bot_handle: &str) -> bool {
    let clean_bot = bot_handle.trim().trim_start_matches('@');
    if clean_bot.is_empty() {
        return false;
    }
    msg.reply_to_message
        .as_deref()
        .and_then(|parent| parent.from.as_ref())
        .and_then(|author| author.username.as_deref())
        .map(|u| u.trim().trim_start_matches('@'))
        .is_some_and(|parent_handle| parent_handle.eq_ignore_ascii_case(clean_bot))
}

impl TelegramChannel {
    pub(super) async fn query_bot_username(&self) -> Result<String> {
        let resp = self
            .proxy_http_client()
            .get(self.api_url("getMe"))
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err))?;

        if !resp.status().is_success() {
            anyhow::bail!("Telegram getMe failed with HTTP {}", resp.status());
        }

        let parsed: GetMeEnvelope = resp.json().await.map_err(|err| self.scrub_http_error(err))?;
        let handle = parsed
            .result
            .and_then(|acc| acc.username)
            .map(|u| u.trim().trim_start_matches('@').to_string())
            .filter(|u| !u.is_empty())
            .context("Telegram getMe response missing bot username")?;
        Ok(handle)
    }

    pub(super) async fn ensure_bot_username_cached(&self) -> Option<String> {
        let cached = self.cached_bot_handle.lock().clone();
        if let Some(existing) = cached {
            return Some(existing);
        }
        match self.query_bot_username().await {
            Ok(handle) => {
                *self.cached_bot_handle.lock() = Some(handle.clone());
                Some(handle)
            }
            Err(err) => {
                tracing::warn!("Telegram: unable to resolve bot username via getMe: {err}");
                None
            }
        }
    }

    pub(super) async fn poll_updates_batch(&self, offset: i64) -> Result<Value> {
        let req_payload = json!({
            "offset": offset,
            "timeout": LONG_POLL_WINDOW_SECS,
            "allowed_updates": ["message"],
        });

        let resp = self
            .proxy_http_client()
            .post(self.api_url("getUpdates"))
            .json(&req_payload)
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err).context("Telegram poll error"))?;

        resp.json()
            .await
            .map_err(|err| self.scrub_http_error(err).context("Telegram parse error"))
    }

    pub(super) async fn check_get_me_ok(&self) -> Result<bool> {
        let resp = self
            .proxy_http_client()
            .get(self.api_url("getMe"))
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err))?;
        Ok(resp.status().is_success())
    }

    /// Translate a single Telegram update JSON object into a [`ChannelMessage`] when
    /// sender authorization and group-reply rules permit it.
    pub(super) fn convert_update_to_message(&self, raw_update: &Value) -> Option<ChannelMessage> {
        let parsed_update: TgUpdateItem = serde_json::from_value(raw_update.clone()).ok()?;
        let msg = parsed_update.message?;
        let raw_text = msg.text.as_deref().or(msg.caption.as_deref())?;

        let raw_username = msg
            .from
            .as_ref()
            .and_then(|f| f.username.as_deref())
            .map(Self::clean_handle)
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| "unknown".to_string());

        let numeric_uid = msg.from.as_ref().and_then(|f| f.id).map(|n| n.to_string());
        let sender_is_bot = msg.from.as_ref().is_some_and(|f| f.is_bot);

        let sender_display = msg
            .from
            .as_ref()
            .and_then(|f| f.first_name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| (raw_username != "unknown").then(|| raw_username.clone()));

        let mut candidate_keys = vec![raw_username.as_str()];
        if let Some(uid) = numeric_uid.as_deref() {
            candidate_keys.push(uid);
        }
        if !self.any_account_permitted(candidate_keys) {
            return None;
        }

        let sender_key = if raw_username == "unknown" {
            numeric_uid.unwrap_or_else(|| "unknown".to_string())
        } else {
            raw_username
        };

        let chat = msg.chat.as_ref()?;
        let chat_id = chat.id?.to_string();
        let chat_type_str = chat.chat_type.as_deref().unwrap_or("private");
        let is_group = matches!(chat_type_str, "group" | "supergroup" | "channel");
        let thread_id = msg.message_thread_id.map(|tid| tid.to_string());

        let chat_kind = if is_group && thread_id.is_some() {
            ChatKind::Thread
        } else if is_group {
            ChatKind::Group
        } else {
            ChatKind::Dm
        };

        let chat_title = chat
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);

        let cached_bot = self.cached_bot_handle.lock().clone();
        let bot_mentioned = cached_bot
            .as_deref()
            .is_some_and(|bot| !locate_bot_handle_spans(raw_text, bot).is_empty() || reply_targets_bot(&msg, bot));

        let enforce_mention_drop = matches!(self.reply_mode, GroupReplyMode::MentionOnly);
        if enforce_mention_drop && is_group && !bot_mentioned {
            return None;
        }

        let body_text = if enforce_mention_drop && is_group {
            let bot = cached_bot.as_deref()?;
            strip_bot_handles_and_collapse(raw_text, bot)?
        } else {
            raw_text.to_string()
        };

        let formatted_content = if is_group {
            let label = sender_display.as_deref().unwrap_or(sender_key.as_str());
            format!("[Telegram Group] {label}: {body_text}")
        } else {
            body_text
        };

        let reply_target = thread_id
            .as_ref()
            .map_or_else(|| chat_id.clone(), |tid| format!("{chat_id}:{tid}"));

        let message_id = msg.message_id.unwrap_or(0);
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        Some(ChannelMessage {
            id: format!("telegram_{chat_id}_{message_id}"),
            sender: sender_key,
            reply_target,
            content: formatted_content,
            channel: "telegram".to_string(),
            timestamp: now_secs,
            chat_kind,
            chat_title,
            sender_display,
            thread_ts: thread_id,
            mentioned_uuids: Vec::new(),
            mentioned: bot_mentioned,
            is_group_hint: is_group,
            sender_is_bot,
        })
    }

    pub(super) async fn respond_to_unpermitted_update(&self, raw_update: &Value) {
        let Ok(parsed) = serde_json::from_value::<TgUpdateItem>(raw_update.clone()) else {
            return;
        };
        let Some(msg) = parsed.message else {
            return;
        };
        let Some(text) = msg.text.as_deref() else {
            return;
        };
        let Some(chat_id) = msg.chat.as_ref().and_then(|c| c.id).map(|id| id.to_string()) else {
            return;
        };

        let clean_username = msg
            .from
            .as_ref()
            .and_then(|f| f.username.as_deref())
            .map(Self::clean_handle)
            .unwrap_or_else(|| "unknown".to_string());
        let clean_uid = msg
            .from
            .as_ref()
            .and_then(|f| f.id)
            .map(|id| Self::clean_handle(&id.to_string()));

        let mut check_ids = vec![clean_username.as_str()];
        if let Some(ref uid) = clean_uid {
            check_ids.push(uid.as_str());
        }
        if self.any_account_permitted(check_ids) {
            return;
        }

        let preferred_id = clean_uid
            .clone()
            .or_else(|| (!clean_username.is_empty() && clean_username != "unknown").then(|| clean_username.clone()));

        if let Some(code) = parse_bind_command_code(text) {
            self.process_bind_attempt(&chat_id, code, preferred_id.as_deref()).await;
            return;
        }

        tracing::warn!(
            username = %clean_username,
            user_id = %clean_uid.as_deref().unwrap_or("unknown"),
            "Telegram: blocked message from unpermitted account"
        );

        let hint_id = preferred_id.unwrap_or_else(|| "YOUR_TELEGRAM_ID".to_string());
        let notice = format!(
            "🔐 This bot requires operator approval.\n\nRun in operator terminal:\n`prx channel bind-telegram {hint_id}`\n\nThen resend your message."
        );
        let _ = self.send(&SendMessage::new(notice, &chat_id)).await;

        if self.has_active_pairing_code() {
            let _ = self
                .send(&SendMessage::new(
                    "ℹ️ With a one-time operator pairing code, you can also send `/bind <code>`.",
                    &chat_id,
                ))
                .await;
        }
    }

    async fn process_bind_attempt(&self, chat_id: &str, code: &str, preferred_id: Option<&str>) {
        let Some(ref guard) = self.pairing_guard else {
            let _ = self
                .send(&SendMessage::new(
                    "ℹ️ Pairing mode is inactive. Ask the operator to add your ID under [channels_config.telegram.allowed_users].",
                    chat_id,
                ))
                .await;
            return;
        };

        match guard.try_pair(code, chat_id).await {
            Ok(Some(_issued_token)) => {
                let Some(account_id) = preferred_id else {
                    let _ = self
                        .send(&SendMessage::new(
                            "❌ Unable to determine a stable Telegram user ID or username for this account.",
                            chat_id,
                        ))
                        .await;
                    return;
                };

                self.grant_runtime_allowlist(account_id);
                match self.store_paired_account(account_id).await {
                    Ok(()) => {
                        tracing::info!(identity = %account_id, "Telegram: paired and persisted account");
                        let _ = self
                            .send(&SendMessage::new(
                                "✅ Telegram account bound. You can message OpenPRX now.",
                                chat_id,
                            ))
                            .await;
                    }
                    Err(err) => {
                        tracing::error!(error = %err, "Telegram: runtime bind succeeded but config persistence failed");
                        let _ = self
                            .send(&SendMessage::new(
                                "⚠️ Bound for the active process, but writing config.toml failed; check file permissions.",
                                chat_id,
                            ))
                            .await;
                    }
                }
            }
            Ok(None) => {
                let _ = self
                    .send(&SendMessage::new(
                        "❌ Invalid pairing code. Request the current code from the operator.",
                        chat_id,
                    ))
                    .await;
            }
            Err(cooldown_secs) => {
                let _ = self
                    .send(&SendMessage::new(
                        format!("⏳ Too many failed bind attempts. Retry after {cooldown_secs}s."),
                        chat_id,
                    ))
                    .await;
            }
        }
    }

    pub(super) async fn run_long_poll_loop(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        let mut next_offset: i64 = 0;
        let requires_handle =
            self.legacy_mention_only || matches!(self.reply_mode, GroupReplyMode::MentionOnly | GroupReplyMode::Smart);

        if requires_handle {
            let _ = self.ensure_bot_username_cached().await;
        }

        tracing::info!("Telegram long-poll listener active");

        loop {
            if requires_handle && self.cached_bot_handle.lock().is_none() {
                let _ = self.ensure_bot_username_cached().await;
            }

            let envelope = match self.poll_updates_batch(next_offset).await {
                Ok(payload) => payload,
                Err(err) => {
                    tracing::warn!("{err:#}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };

            record_upstream(self.name());

            let status_ok = envelope.get("ok").and_then(Value::as_bool).unwrap_or(true);
            if !status_ok {
                let code = envelope.get("error_code").and_then(Value::as_i64).unwrap_or_default();
                let detail = self.scrubbed_api_description(&envelope);
                if code == 409 {
                    tracing::warn!(
                        "Telegram getUpdates conflict (409): {detail}. Verify only one process polls this bot token."
                    );
                    tokio::time::sleep(Duration::from_secs(2)).await;
                } else {
                    tracing::warn!(error_code = code, "Telegram getUpdates error: {detail}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
                continue;
            }

            let Some(updates) = envelope.get("result").and_then(Value::as_array) else {
                continue;
            };

            for item in updates {
                if let Some(uid) = item.get("update_id").and_then(Value::as_i64) {
                    next_offset = uid.saturating_add(1);
                }

                let Some(admitted_msg) = self.convert_update_to_message(item) else {
                    self.respond_to_unpermitted_update(item).await;
                    continue;
                };

                self.fire_best_effort_typing(&admitted_msg.reply_target).await;

                if tx.send(admitted_msg).await.is_err() {
                    return Ok(());
                }
            }
        }
    }

    async fn fire_best_effort_typing(&self, reply_target: &str) {
        let (chat_id, thread_id) = Self::split_target_and_topic(reply_target, None);
        let mut payload = json!({
            "chat_id": chat_id,
            "action": "typing",
        });
        if let (Some(tid), Some(obj)) = (thread_id, payload.as_object_mut()) {
            obj.insert("message_thread_id".to_string(), Value::String(tid));
        }
        let _ = self
            .proxy_http_client()
            .post(self.api_url("sendChatAction"))
            .json(&payload)
            .send()
            .await
            .map_err(|err| self.scrub_http_error(err));
    }
}
