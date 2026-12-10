//! Discord Gateway v10 frame types, `MESSAGE_CREATE` normalization, and WebSocket session loop.

use super::open_discord_gateway_socket;
use super::text::{strip_bot_mention_tokens, text_mentions_bot_id};
use crate::channels::activity::record_upstream;
use crate::channels::traits::{ChannelMessage, ChatKind};
use crate::config::GroupReplyMode;
use anyhow::{Context, Result, anyhow};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsFrame;
use uuid::Uuid;

const DEFAULT_HEARTBEAT_MS: u64 = 41_250;
/// Bitmask for `GUILDS (1) | GUILD_MESSAGES (512) | DIRECT_MESSAGES (4096) | MESSAGE_CONTENT (32768)`.
const GATEWAY_INTENTS_MASK: u64 = 37_377;

const OP_DISPATCH: u64 = 0;
const OP_HEARTBEAT: u64 = 1;
const OP_IDENTIFY: u64 = 2;
const OP_RESUME: u64 = 6;
const OP_RECONNECT: u64 = 7;
const OP_INVALID_SESSION: u64 = 9;
const OP_HELLO: u64 = 10;

/// Discord channel types representing guild threads (`ANNOUNCEMENT_THREAD`, `PUBLIC_THREAD`, `PRIVATE_THREAD`).
const THREAD_CHANNEL_TYPES: [u64; 3] = [10, 11, 12];

#[derive(Debug, Deserialize)]
struct GatewayEnvelope {
    op: u64,
    s: Option<i64>,
    t: Option<String>,
    #[serde(default)]
    d: Value,
}

#[derive(Debug, Deserialize)]
struct HelloPayload {
    heartbeat_interval: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct ReadyPayload {
    session_id: Option<String>,
    resume_gateway_url: Option<String>,
    user: Option<ReadyBotUser>,
}

#[derive(Debug, Deserialize)]
struct ReadyBotUser {
    id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct MessageCreateEvent {
    pub(super) id: Option<String>,
    pub(super) channel_id: Option<String>,
    pub(super) guild_id: Option<String>,
    #[serde(rename = "type")]
    pub(super) message_type: Option<u64>,
    pub(super) channel_type: Option<u64>,
    pub(super) content: Option<String>,
    pub(super) author: Option<DiscordAuthor>,
    #[serde(default)]
    pub(super) mentions: Vec<MentionedAccount>,
    pub(super) referenced_message: Option<Box<ReferencedParent>>,
    pub(super) thread: Option<ThreadDescriptor>,
}

#[derive(Debug, Deserialize)]
pub(super) struct DiscordAuthor {
    pub(super) id: Option<String>,
    pub(super) username: Option<String>,
    pub(super) global_name: Option<String>,
    #[serde(default)]
    pub(super) bot: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct MentionedAccount {
    pub(super) id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ReferencedParent {
    pub(super) author: Option<DiscordAuthor>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ThreadDescriptor {
    pub(super) id: Option<String>,
}

pub(super) struct InboundFilterPolicy<'a> {
    pub(super) bot_user_id: &'a str,
    pub(super) guild_restriction: Option<&'a str>,
    pub(super) allowed_users: &'a [String],
    pub(super) listen_to_bots: bool,
    pub(super) group_reply_mode: GroupReplyMode,
}

#[derive(Default)]
pub(super) struct ResumeCursor {
    pub(super) session_id: Option<String>,
    pub(super) resume_gateway_url: Option<String>,
    pub(super) sequence: Option<i64>,
}

pub(super) fn user_passes_allowlist(allowed_users: &[String], author_id: &str) -> bool {
    !author_id.is_empty() && allowed_users.iter().any(|rule| rule == "*" || rule == author_id)
}

/// Convert a Discord `MESSAGE_CREATE` payload into a [`ChannelMessage`] when it passes
/// self-filtering, bot-filtering, allowlist, guild scope, and group-reply policy.
pub(super) fn evaluate_message_create(
    event: &MessageCreateEvent,
    policy: &InboundFilterPolicy<'_>,
) -> Option<ChannelMessage> {
    let _ = event.message_type;
    let author = event.author.as_ref()?;
    let author_id = author.id.as_deref().unwrap_or("");
    if author_id.is_empty() {
        return None;
    }
    if !policy.bot_user_id.is_empty() && author_id == policy.bot_user_id {
        return None;
    }

    let sender_is_bot = author.bot;
    if sender_is_bot && !policy.listen_to_bots {
        return None;
    }

    if !user_passes_allowlist(policy.allowed_users, author_id) {
        tracing::warn!(author_id = %author_id, "Discord: rejected message from non-allowlisted user");
        return None;
    }

    if let (Some(expected_guild), Some(actual_guild)) = (policy.guild_restriction, event.guild_id.as_deref()) {
        if actual_guild != expected_guild {
            return None;
        }
    }

    let raw_content = event.content.as_deref().unwrap_or("");
    let is_guild = event.guild_id.as_deref().is_some_and(|g| !g.is_empty());
    let channel_id = event.channel_id.as_deref().unwrap_or("");

    let is_thread_channel = event
        .channel_type
        .is_some_and(|kind| THREAD_CHANNEL_TYPES.contains(&kind))
        || event
            .thread
            .as_ref()
            .and_then(|t| t.id.as_deref())
            .is_some_and(|id| !id.is_empty());

    let chat_kind = if !is_guild {
        ChatKind::Dm
    } else if is_thread_channel {
        ChatKind::Thread
    } else {
        ChatKind::Group
    };

    let thread_ts = if chat_kind == ChatKind::Thread {
        event
            .thread
            .as_ref()
            .and_then(|t| t.id.as_deref())
            .filter(|id| !id.is_empty())
            .or_else(|| (!channel_id.is_empty()).then_some(channel_id))
            .map(str::to_string)
    } else {
        None
    };

    let bot_mentioned = detect_bot_addressing(event, raw_content, policy.bot_user_id);

    let normalized_text = match policy.group_reply_mode {
        GroupReplyMode::Smart => {
            let trimmed = raw_content.trim();
            if trimmed.is_empty() {
                return None;
            }
            trimmed.to_string()
        }
        GroupReplyMode::MentionOnly if is_guild => {
            if !bot_mentioned {
                return None;
            }
            let stripped = strip_bot_mention_tokens(raw_content, policy.bot_user_id);
            if stripped.is_empty() {
                return None;
            }
            stripped
        }
        GroupReplyMode::MentionOnly | GroupReplyMode::Off => {
            let candidate = if matches!(policy.group_reply_mode, GroupReplyMode::MentionOnly) {
                strip_bot_mention_tokens(raw_content, policy.bot_user_id)
            } else {
                raw_content.trim().to_string()
            };
            if candidate.is_empty() {
                return None;
            }
            candidate
        }
    };

    let sender_display = author
        .global_name
        .as_deref()
        .or(author.username.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);

    let msg_id = event.id.as_deref().filter(|id| !id.is_empty()).map_or_else(
        || format!("discord_{}", Uuid::new_v4()),
        |snowflake| format!("discord_{snowflake}"),
    );

    let reply_target = if channel_id.is_empty() {
        author_id.to_string()
    } else {
        channel_id.to_string()
    };

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    Some(ChannelMessage {
        id: msg_id,
        sender: author_id.to_string(),
        reply_target,
        content: normalized_text,
        channel: "discord".to_string(),
        timestamp: now_secs,
        chat_kind,
        chat_title: None,
        sender_display,
        thread_ts,
        mentioned_uuids: Vec::new(),
        mentioned: bot_mentioned,
        is_group_hint: is_guild,
        sender_is_bot,
    })
}

fn detect_bot_addressing(event: &MessageCreateEvent, raw_content: &str, bot_user_id: &str) -> bool {
    if bot_user_id.is_empty() {
        return false;
    }
    if text_mentions_bot_id(raw_content, bot_user_id) {
        return true;
    }
    if event
        .mentions
        .iter()
        .any(|account| account.id.as_deref() == Some(bot_user_id))
    {
        return true;
    }
    event
        .referenced_message
        .as_deref()
        .and_then(|parent| parent.author.as_ref())
        .and_then(|parent_author| parent_author.id.as_deref())
        .is_some_and(|parent_id| parent_id == bot_user_id)
}

fn build_gateway_endpoint(base_gateway: &str) -> String {
    format!("{}/?v=10&encoding=json", base_gateway.trim_end_matches('/'))
}

fn format_heartbeat_frame(sequence: Option<i64>) -> WsFrame {
    let payload = json!({
        "op": OP_HEARTBEAT,
        "d": sequence,
    });
    WsFrame::Text(payload.to_string().into())
}

/// Connect to the Discord Gateway, perform Hello + Identify/Resume, and forward
/// `MESSAGE_CREATE` events until the stream closes or the receiver drops.
pub(super) async fn run_gateway_session(
    gateway_base: &str,
    bot_token: &str,
    initial_bot_id: &str,
    guild_restriction: Option<&str>,
    allowed_users: &[String],
    listen_to_bots: bool,
    group_reply_mode: GroupReplyMode,
    cursor: &mut ResumeCursor,
    tx: &mpsc::Sender<ChannelMessage>,
) -> Result<bool> {
    let target_base = cursor
        .resume_gateway_url
        .as_deref()
        .filter(|u| !u.is_empty())
        .unwrap_or(gateway_base);
    let socket_endpoint = build_gateway_endpoint(target_base);

    tracing::info!("Discord: opening Gateway v10 session");
    let socket = open_discord_gateway_socket(&socket_endpoint).await?;
    let (mut sink, mut stream) = socket.split();

    let first_frame = stream
        .next()
        .await
        .ok_or_else(|| anyhow!("Discord Gateway closed before Hello frame"))?
        .context("Discord Gateway transport error reading Hello")?;
    record_upstream("discord");

    let hello_env: GatewayEnvelope = serde_json::from_str(
        &first_frame
            .to_text()
            .context("Discord Hello frame was not UTF-8 text")?,
    )
    .context("invalid JSON in Discord Hello frame")?;
    if hello_env.op != OP_HELLO {
        return Err(anyhow!("expected Discord Hello (op 10), received op {}", hello_env.op));
    }
    let heartbeat_ms = serde_json::from_value::<HelloPayload>(hello_env.d)
        .ok()
        .and_then(|h| h.heartbeat_interval)
        .filter(|&ms| ms >= 1_000)
        .unwrap_or(DEFAULT_HEARTBEAT_MS);

    let auth_payload = match (&cursor.session_id, cursor.sequence) {
        (Some(sess_id), Some(seq)) => json!({
            "op": OP_RESUME,
            "d": {
                "token": bot_token,
                "session_id": sess_id,
                "seq": seq,
            }
        }),
        _ => json!({
            "op": OP_IDENTIFY,
            "d": {
                "token": bot_token,
                "intents": GATEWAY_INTENTS_MASK,
                "properties": {
                    "os": std::env::consts::OS,
                    "browser": "openprx",
                    "device": "openprx",
                }
            }
        }),
    };
    sink.send(WsFrame::Text(auth_payload.to_string().into())).await?;

    let mut active_bot_id = initial_bot_id.to_string();
    let mut heartbeat_ticker = tokio::time::interval(Duration::from_millis(heartbeat_ms));
    // Consume the immediate first tick so we beat on the requested interval.
    heartbeat_ticker.tick().await;

    loop {
        tokio::select! {
            _ = heartbeat_ticker.tick() => {
                if sink.send(format_heartbeat_frame(cursor.sequence)).await.is_err() {
                    return Ok(true);
                }
            }
            maybe_frame = stream.next() => {
                record_upstream("discord");
                let frame = match maybe_frame {
                    Some(Ok(WsFrame::Text(text))) => text,
                    Some(Ok(WsFrame::Close(_))) | None => return Ok(true),
                    Some(Ok(WsFrame::Ping(payload))) => {
                        if sink.send(WsFrame::Pong(payload)).await.is_err() {
                            return Ok(true);
                        }
                        continue;
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(err)) => {
                        tracing::warn!(error = %err, "Discord Gateway read error");
                        return Ok(true);
                    }
                };

                let Ok(envelope) = serde_json::from_str::<GatewayEnvelope>(frame.as_ref()) else {
                    continue;
                };

                if let Some(seq) = envelope.s {
                    cursor.sequence = Some(seq);
                }

                match envelope.op {
                    OP_HEARTBEAT => {
                        if sink.send(format_heartbeat_frame(cursor.sequence)).await.is_err() {
                            return Ok(true);
                        }
                    }
                    OP_RECONNECT => {
                        tracing::info!("Discord Gateway requested reconnect (op 7)");
                        return Ok(true);
                    }
                    OP_INVALID_SESSION => {
                        let resumable = envelope.d.as_bool().unwrap_or(false);
                        if !resumable {
                            cursor.session_id = None;
                            cursor.resume_gateway_url = None;
                            cursor.sequence = None;
                        }
                        tracing::warn!(resumable = resumable, "Discord Gateway invalidated session (op 9)");
                        return Ok(true);
                    }
                    OP_DISPATCH => {
                        let dispatch_name = envelope.t.as_deref().unwrap_or("");
                        if dispatch_name == "READY" {
                            if let Ok(ready) = serde_json::from_value::<ReadyPayload>(envelope.d) {
                                if let Some(sid) = ready.session_id.filter(|s| !s.is_empty()) {
                                    cursor.session_id = Some(sid);
                                }
                                if let Some(url) = ready.resume_gateway_url.filter(|u| !u.is_empty()) {
                                    cursor.resume_gateway_url = Some(url);
                                }
                                if let Some(uid) = ready.user.and_then(|u| u.id).filter(|id| !id.is_empty()) {
                                    active_bot_id = uid;
                                }
                            }
                            tracing::info!("Discord Gateway session READY");
                            continue;
                        }

                        if dispatch_name != "MESSAGE_CREATE" {
                            continue;
                        }

                        let Ok(msg_event) = serde_json::from_value::<MessageCreateEvent>(envelope.d) else {
                            continue;
                        };

                        let policy = InboundFilterPolicy {
                            bot_user_id: &active_bot_id,
                            guild_restriction,
                            allowed_users,
                            listen_to_bots,
                            group_reply_mode,
                        };

                        if let Some(admitted) = evaluate_message_create(&msg_event, &policy) {
                            if tx.send(admitted).await.is_err() {
                                return Ok(false);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_policy<'a>(allowed: &'a [String], mode: GroupReplyMode, listen_to_bots: bool) -> InboundFilterPolicy<'a> {
        InboundFilterPolicy {
            bot_user_id: "900",
            guild_restriction: Some("G1"),
            allowed_users: allowed,
            listen_to_bots,
            group_reply_mode: mode,
        }
    }

    #[test]
    fn guild_mention_reply_to_bot_and_bot_author_flags_are_classified_accurately() {
        let allow_all = vec!["*".to_string()];

        // 1. Reply-to-bot in a guild thread under Smart mode sets ChatKind::Thread, thread_ts, mentioned=true, is_group_hint=true
        let reply_in_thread: MessageCreateEvent = serde_json::from_value(json!({
            "id": "5501",
            "channel_id": "TH_77",
            "guild_id": "G1",
            "channel_type": 11,
            "content": "thanks, can you also check logs?",
            "author": { "id": "U42", "username": "prx_user", "global_name": "PRX Operator", "bot": false },
            "referenced_message": {
                "author": { "id": "900", "username": "prx_bot", "bot": true }
            }
        }))
        .expect("test: valid MESSAGE_CREATE JSON");

        let smart_msg = evaluate_message_create(
            &reply_in_thread,
            &sample_policy(&allow_all, GroupReplyMode::Smart, false),
        )
        .expect("test: smart mode admits reply-to-bot in thread");
        assert_eq!(smart_msg.id, "discord_5501");
        assert_eq!(smart_msg.chat_kind, ChatKind::Thread);
        assert_eq!(smart_msg.thread_ts.as_deref(), Some("TH_77"));
        assert!(smart_msg.mentioned, "replying to bot must set mentioned=true");
        assert!(smart_msg.is_group_hint, "guild thread must carry is_group_hint=true");
        assert!(!smart_msg.sender_is_bot);
        assert_eq!(smart_msg.sender_display.as_deref(), Some("PRX Operator"));

        // 2. Unmentioned guild message is dropped in MentionOnly but admitted in Smart mode with mentioned=false
        let unmentioned_guild: MessageCreateEvent = serde_json::from_value(json!({
            "id": "5502",
            "channel_id": "C_10",
            "guild_id": "G1",
            "content": "general discussion",
            "author": { "id": "U42", "username": "prx_user", "bot": false }
        }))
        .expect("test: valid guild JSON");

        assert!(
            evaluate_message_create(
                &unmentioned_guild,
                &sample_policy(&allow_all, GroupReplyMode::MentionOnly, false)
            )
            .is_none(),
            "MentionOnly must drop unmentioned guild message"
        );

        let smart_unmentioned = evaluate_message_create(
            &unmentioned_guild,
            &sample_policy(&allow_all, GroupReplyMode::Smart, false),
        )
        .expect("test: Smart mode passes unmentioned guild message to central gate");
        assert_eq!(smart_unmentioned.chat_kind, ChatKind::Group);
        assert_eq!(smart_unmentioned.thread_ts, None);
        assert!(!smart_unmentioned.mentioned);
        assert!(smart_unmentioned.is_group_hint);

        // 3. Peer bot message is dropped when listen_to_bots=false and tagged sender_is_bot=true when listen_to_bots=true
        let peer_bot_msg: MessageCreateEvent = serde_json::from_value(json!({
            "id": "5503",
            "channel_id": "C_10",
            "guild_id": "G1",
            "content": "<@900> sync",
            "author": { "id": "B88", "username": "peer_service", "bot": true }
        }))
        .expect("test: valid bot JSON");

        assert!(
            evaluate_message_create(&peer_bot_msg, &sample_policy(&allow_all, GroupReplyMode::Off, false)).is_none(),
            "peer bot must be ignored when listen_to_bots is false"
        );
        let admitted_bot =
            evaluate_message_create(&peer_bot_msg, &sample_policy(&allow_all, GroupReplyMode::Smart, true))
                .expect("test: peer bot admitted when listen_to_bots is true");
        assert!(admitted_bot.sender_is_bot, "author.bot must propagate to sender_is_bot");
        assert!(admitted_bot.mentioned);
    }

    #[test]
    fn dm_bypasses_guild_restriction_and_sets_dm_chat_kind() {
        let allow_user = vec!["U42".to_string()];
        let dm_event: MessageCreateEvent = serde_json::from_value(json!({
            "id": "6001",
            "channel_id": "DM_99",
            "content": "direct ping",
            "author": { "id": "U42", "username": "prx_user", "bot": false }
        }))
        .expect("test: valid DM JSON");

        let msg = evaluate_message_create(
            &dm_event,
            &sample_policy(&allow_user, GroupReplyMode::MentionOnly, false),
        )
        .expect("test: DM from allowlisted user must pass even under guild filter and MentionOnly");
        assert_eq!(msg.chat_kind, ChatKind::Dm);
        assert!(!msg.is_group_hint);
        assert_eq!(msg.reply_target, "DM_99");
        assert_eq!(msg.content, "direct ping");
    }
}
