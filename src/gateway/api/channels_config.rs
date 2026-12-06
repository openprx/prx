//! Structured External IM Channel configuration API (`/api/channels/config`).
//!
//! Exposes safe read/write/delete operations over the 14 external IM channels
//! under `[channels_config]`:
//!
//! - `GET /api/channels/config`: returns every supported channel's configured
//!   state, redacted non-secret settings, boolean secret-presence map, and
//!   whether the desired configuration differs from the running daemon.
//!   Secret values are NEVER returned.
//! - `PUT /api/channels/config/{name}`: validates and commits a channel
//!   configuration through [`manage::commit_as_owner`], encrypting secrets at
//!   rest and preserving existing stored secrets when omitted or blank on
//!   update. Requires `If-Match: <revision>`.
//! - `DELETE /api/channels/config/{name}`: removes a channel configuration
//!   through [`manage::commit_as_owner`]. Requires `If-Match: <revision>`.

use super::AppState;
use super::capabilities::confirms_high_risk;
use super::manage::{self, Write, WriteQuery};
use crate::channels::email_channel::EmailConfig;
use crate::config::files::ConfigRevisionConflict;
use crate::config::manage::{
    ChannelConfigValue, ConfigTransactionError, ConfigTransactions, EXTERNAL_IM_CHANNELS, ManageError, ManagedChange,
};
use crate::config::schema::{
    ChannelsConfig, DingTalkConfig, DiscordConfig, DmPolicy, GroupPolicy, GroupReplyMode, IMessageConfig, IrcConfig,
    LarkConfig, LarkReceiveMode, MattermostConfig, NextcloudTalkConfig, QQConfig, SignalConfig,
    SignalStormProtectionConfig, SlackConfig, StreamMode, TelegramConfig, WebhookConfig, WhatsAppConfig,
};
use crate::config::secret_paths::REDACTION_MASK;
use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Serialize)]
struct ChannelConfigEntry {
    name: &'static str,
    configured: bool,
    enabled: bool,
    restart_required: bool,
    config: Value,
    secrets: BTreeMap<&'static str, bool>,
}

#[derive(Serialize)]
struct ChannelsConfigListResponse {
    revision: String,
    channels: Vec<ChannelConfigEntry>,
}

#[derive(Serialize)]
struct PutChannelConfigResponse {
    revision: String,
    channel: ChannelConfigEntry,
    restart_required: bool,
}

#[derive(Serialize)]
struct DeleteChannelConfigResponse {
    revision: String,
    name: &'static str,
    configured: bool,
    restart_required: bool,
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn bad_request(message: impl Into<String>) -> Response {
    error_response(StatusCode::BAD_REQUEST, message)
}

fn unknown_channel_response() -> Response {
    error_response(
        StatusCode::NOT_FOUND,
        format!(
            "Unknown channel. Supported channels: {}",
            EXTERNAL_IM_CHANNELS.join(", ")
        ),
    )
}

fn canonical_channel_name(raw: &str) -> Option<&'static str> {
    EXTERNAL_IM_CHANNELS.iter().copied().find(|&name| name == raw)
}

fn write_of(uri: &Uri, headers: &HeaderMap) -> Result<Write, Box<Response>> {
    let raw = headers.get(header::IF_MATCH).ok_or_else(|| {
        Box::new(bad_request(
            "If-Match is required: pass the config revision from GET /api/channels/config",
        ))
    })?;
    if raw.to_str().is_ok_and(|value| value.trim() == "*") {
        return Err(Box::new(bad_request(
            "If-Match must name the config revision; `*` is refused",
        )));
    }
    Write::of(&WriteQuery::confirming(confirms_high_risk(uri)), headers)
}

fn secret_present(value: Option<&str>) -> bool {
    value.is_some_and(|raw| !raw.trim().is_empty())
}

fn trim_opt(value: Option<String>) -> Option<String> {
    value.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn opt_differs<T: Serialize>(desired: Option<&T>, running: Option<&T>) -> bool {
    match (desired, running) {
        (None, None) => false,
        (Some(_), None) | (None, Some(_)) => true,
        (Some(d), Some(r)) => serde_json::to_value(d).ok() != serde_json::to_value(r).ok(),
    }
}

fn resolve_required_secret(
    incoming: Option<&str>,
    existing: Option<&str>,
    field_name: &str,
) -> Result<String, Box<Response>> {
    if let Some(raw) = incoming {
        let trimmed = raw.trim();
        if trimmed == REDACTION_MASK {
            return Err(Box::new(bad_request(format!(
                "{field_name} must not be the redaction mask `{REDACTION_MASK}`"
            ))));
        }
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    if let Some(stored) = existing
        && !stored.trim().is_empty()
    {
        return Ok(stored.to_string());
    }
    Err(Box::new(bad_request(format!("{field_name} is required"))))
}

fn resolve_optional_secret(
    incoming: Option<&str>,
    existing: Option<&str>,
    field_name: &str,
) -> Result<Option<String>, Box<Response>> {
    if let Some(raw) = incoming {
        let trimmed = raw.trim();
        if trimmed == REDACTION_MASK {
            return Err(Box::new(bad_request(format!(
                "{field_name} must not be the redaction mask `{REDACTION_MASK}`"
            ))));
        }
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_string()));
        }
    }
    Ok(existing.filter(|stored| !stored.trim().is_empty()).map(str::to_string))
}

fn is_channel_configured(channels: &ChannelsConfig, name: &str) -> bool {
    match name {
        "telegram" => channels.telegram.is_some(),
        "lark" => channels.lark.is_some(),
        "dingtalk" => channels.dingtalk.is_some(),
        "qq" => channels.qq.is_some(),
        "discord" => channels.discord.is_some(),
        "slack" => channels.slack.is_some(),
        "whatsapp" => channels.whatsapp.is_some(),
        "webhook" => channels.webhook.is_some(),
        "mattermost" => channels.mattermost.is_some(),
        "nextcloud_talk" => channels.nextcloud_talk.is_some(),
        "email" => channels.email.is_some(),
        "irc" => channels.irc.is_some(),
        "signal" => channels.signal.is_some(),
        "imessage" => channels.imessage.is_some(),
        _ => false,
    }
}

#[allow(clippy::too_many_lines)]
fn build_entry(name: &'static str, desired: &ChannelsConfig, running: &ChannelsConfig) -> ChannelConfigEntry {
    let mut secrets = BTreeMap::new();
    let (configured, restart_required, config) = match name {
        "telegram" => {
            let d = desired.telegram.as_ref();
            secrets.insert("bot_token", secret_present(d.map(|c| c.bot_token.as_str())));
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "allowed_users": c.allowed_users,
                        "stream_mode": c.stream_mode,
                        "draft_update_interval_ms": c.draft_update_interval_ms,
                        "interrupt_on_new_message": c.interrupt_on_new_message,
                        "mention_only": c.mention_only,
                        "group_reply_mode": c.group_reply_mode,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.telegram.as_ref()), cfg)
        }
        "lark" => {
            let d = desired.lark.as_ref();
            secrets.insert("app_secret", secret_present(d.map(|c| c.app_secret.as_str())));
            secrets.insert("encrypt_key", secret_present(d.and_then(|c| c.encrypt_key.as_deref())));
            secrets.insert(
                "verification_token",
                secret_present(d.and_then(|c| c.verification_token.as_deref())),
            );
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "app_id": c.app_id,
                        "allowed_users": c.allowed_users,
                        "use_feishu": c.use_feishu,
                        "receive_mode": c.receive_mode,
                        "port": c.port,
                        "mention_only": c.mention_only,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.lark.as_ref()), cfg)
        }
        "dingtalk" => {
            let d = desired.dingtalk.as_ref();
            secrets.insert("client_secret", secret_present(d.map(|c| c.client_secret.as_str())));
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "client_id": c.client_id,
                        "allowed_users": c.allowed_users,
                        "mention_only": c.mention_only,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.dingtalk.as_ref()), cfg)
        }
        "qq" => {
            let d = desired.qq.as_ref();
            secrets.insert("app_secret", secret_present(d.map(|c| c.app_secret.as_str())));
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "app_id": c.app_id,
                        "allowed_users": c.allowed_users,
                        "mention_only": c.mention_only,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.qq.as_ref()), cfg)
        }
        "discord" => {
            let d = desired.discord.as_ref();
            secrets.insert("bot_token", secret_present(d.map(|c| c.bot_token.as_str())));
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "guild_id": c.guild_id,
                        "allowed_users": c.allowed_users,
                        "listen_to_bots": c.listen_to_bots,
                        "mention_only": c.mention_only,
                        "group_reply_mode": c.group_reply_mode,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.discord.as_ref()), cfg)
        }
        "slack" => {
            let d = desired.slack.as_ref();
            secrets.insert("bot_token", secret_present(d.map(|c| c.bot_token.as_str())));
            secrets.insert("app_token", secret_present(d.and_then(|c| c.app_token.as_deref())));
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "channel_id": c.channel_id,
                        "allowed_users": c.allowed_users,
                        "mention_only": c.mention_only,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.slack.as_ref()), cfg)
        }
        "whatsapp" => {
            let d = desired.whatsapp.as_ref();
            secrets.insert(
                "access_token",
                secret_present(d.and_then(|c| c.access_token.as_deref())),
            );
            secrets.insert(
                "verify_token",
                secret_present(d.and_then(|c| c.verify_token.as_deref())),
            );
            secrets.insert("app_secret", secret_present(d.and_then(|c| c.app_secret.as_deref())));
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "phone_number_id": c.phone_number_id,
                        "session_path": c.session_path,
                        "pair_phone": c.pair_phone,
                        "pair_code": c.pair_code,
                        "allowed_numbers": c.allowed_numbers,
                        "dm_policy": c.dm_policy,
                        "group_policy": c.group_policy,
                        "group_allow_from": c.group_allow_from,
                        "mention_only": c.mention_only,
                        "group_reply_mode": c.group_reply_mode,
                        "ws_url": c.ws_url,
                        "read_pool_size": c.read_pool_size,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.whatsapp.as_ref()), cfg)
        }
        "webhook" => {
            let d = desired.webhook.as_ref();
            secrets.insert("secret", secret_present(d.and_then(|c| c.secret.as_deref())));
            let cfg = d.map_or_else(|| json!({}), |c| json!({ "port": c.port }));
            (d.is_some(), opt_differs(d, running.webhook.as_ref()), cfg)
        }
        "mattermost" => {
            let d = desired.mattermost.as_ref();
            secrets.insert("bot_token", secret_present(d.map(|c| c.bot_token.as_str())));
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "url": c.url,
                        "channel_id": c.channel_id,
                        "allowed_users": c.allowed_users,
                        "thread_replies": c.thread_replies,
                        "mention_only": c.mention_only,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.mattermost.as_ref()), cfg)
        }
        "nextcloud_talk" => {
            let d = desired.nextcloud_talk.as_ref();
            secrets.insert("app_token", secret_present(d.map(|c| c.app_token.as_str())));
            secrets.insert(
                "webhook_secret",
                secret_present(d.and_then(|c| c.webhook_secret.as_deref())),
            );
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "base_url": c.base_url,
                        "allowed_users": c.allowed_users,
                        "mention_only": c.mention_only,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.nextcloud_talk.as_ref()), cfg)
        }
        "email" => {
            let d = desired.email.as_ref();
            secrets.insert("password", secret_present(d.map(|c| c.password.as_str())));
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "imap_host": c.imap_host,
                        "imap_port": c.imap_port,
                        "imap_folder": c.imap_folder,
                        "smtp_host": c.smtp_host,
                        "smtp_port": c.smtp_port,
                        "smtp_tls": c.smtp_tls,
                        "username": c.username,
                        "from_address": c.from_address,
                        "idle_timeout_secs": c.idle_timeout_secs,
                        "allowed_senders": c.allowed_senders,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.email.as_ref()), cfg)
        }
        "irc" => {
            let d = desired.irc.as_ref();
            secrets.insert(
                "server_password",
                secret_present(d.and_then(|c| c.server_password.as_deref())),
            );
            secrets.insert(
                "nickserv_password",
                secret_present(d.and_then(|c| c.nickserv_password.as_deref())),
            );
            secrets.insert(
                "sasl_password",
                secret_present(d.and_then(|c| c.sasl_password.as_deref())),
            );
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "server": c.server,
                        "port": c.port,
                        "nickname": c.nickname,
                        "username": c.username,
                        "channels": c.channels,
                        "allowed_users": c.allowed_users,
                        "mention_only": c.mention_only,
                        "verify_tls": c.verify_tls,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.irc.as_ref()), cfg)
        }
        "signal" => {
            let d = desired.signal.as_ref();
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "http_url": c.http_url,
                        "account": c.account,
                        "mode": c.mode,
                        "cli_path": c.cli_path,
                        "data_dir": c.data_dir,
                        "daemon_http_port": c.daemon_http_port,
                        "group_id": c.group_id,
                        "allowed_from": c.allowed_from,
                        "ignore_attachments": c.ignore_attachments,
                        "ignore_stories": c.ignore_stories,
                        "storm_protection": c.storm_protection,
                        "startup_timeout_ms": c.startup_timeout_ms,
                        "dm_policy": c.dm_policy,
                        "group_policy": c.group_policy,
                        "group_allow_from": c.group_allow_from,
                        "mention_only": c.mention_only,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.signal.as_ref()), cfg)
        }
        "imessage" => {
            let d = desired.imessage.as_ref();
            let cfg = d.map_or_else(
                || json!({}),
                |c| {
                    json!({
                        "allowed_contacts": c.allowed_contacts,
                        "mention_only": c.mention_only,
                    })
                },
            );
            (d.is_some(), opt_differs(d, running.imessage.as_ref()), cfg)
        }
        _ => (false, false, json!({})),
    };

    ChannelConfigEntry {
        name,
        configured,
        enabled: configured,
        restart_required,
        config,
        secrets,
    }
}

// ── Per-channel PUT payloads ──────────────────────────────────────────────────

const fn default_draft_update_interval_ms() -> u64 {
    1000
}

const fn default_imap_port() -> u16 {
    993
}

const fn default_smtp_port() -> u16 {
    465
}

fn default_imap_folder() -> String {
    "INBOX".to_string()
}

const fn default_idle_timeout() -> u64 {
    1740
}

const fn default_true() -> bool {
    true
}

const fn default_irc_port() -> u16 {
    6697
}

fn default_signal_http_url() -> String {
    "http://localhost:8080".to_string()
}

const fn default_signal_startup_timeout_ms() -> u64 {
    30_000
}

#[derive(Deserialize)]
struct PutTelegramBody {
    #[serde(default)]
    bot_token: Option<String>,
    #[serde(default)]
    allowed_users: Vec<String>,
    #[serde(default)]
    stream_mode: StreamMode,
    #[serde(default = "default_draft_update_interval_ms")]
    draft_update_interval_ms: u64,
    #[serde(default)]
    interrupt_on_new_message: bool,
    #[serde(default)]
    mention_only: bool,
    #[serde(default)]
    group_reply_mode: Option<GroupReplyMode>,
}

#[derive(Deserialize)]
struct PutLarkBody {
    #[serde(default)]
    app_id: String,
    #[serde(default)]
    app_secret: Option<String>,
    #[serde(default)]
    encrypt_key: Option<String>,
    #[serde(default)]
    verification_token: Option<String>,
    #[serde(default)]
    allowed_users: Vec<String>,
    #[serde(default)]
    use_feishu: bool,
    #[serde(default)]
    receive_mode: LarkReceiveMode,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    mention_only: bool,
}

#[derive(Deserialize)]
struct PutDingTalkBody {
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    allowed_users: Vec<String>,
    #[serde(default)]
    mention_only: bool,
}

#[derive(Deserialize)]
struct PutQQBody {
    #[serde(default)]
    app_id: String,
    #[serde(default)]
    app_secret: Option<String>,
    #[serde(default)]
    allowed_users: Vec<String>,
    #[serde(default)]
    mention_only: bool,
}

#[derive(Deserialize)]
struct PutDiscordBody {
    #[serde(default)]
    bot_token: Option<String>,
    #[serde(default)]
    guild_id: Option<String>,
    #[serde(default)]
    allowed_users: Vec<String>,
    #[serde(default)]
    listen_to_bots: bool,
    #[serde(default)]
    mention_only: bool,
    #[serde(default)]
    group_reply_mode: Option<GroupReplyMode>,
}

#[derive(Deserialize)]
struct PutSlackBody {
    #[serde(default)]
    bot_token: Option<String>,
    #[serde(default)]
    app_token: Option<String>,
    #[serde(default)]
    channel_id: Option<String>,
    #[serde(default)]
    allowed_users: Vec<String>,
    #[serde(default)]
    mention_only: bool,
}

#[derive(Deserialize)]
struct PutWhatsAppBody {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    phone_number_id: Option<String>,
    #[serde(default)]
    verify_token: Option<String>,
    #[serde(default)]
    app_secret: Option<String>,
    #[serde(default)]
    session_path: Option<String>,
    #[serde(default)]
    pair_phone: Option<String>,
    #[serde(default)]
    pair_code: Option<String>,
    #[serde(default, alias = "allowed_from")]
    allowed_numbers: Vec<String>,
    #[serde(default)]
    dm_policy: DmPolicy,
    #[serde(default)]
    group_policy: GroupPolicy,
    #[serde(default)]
    group_allow_from: Vec<String>,
    #[serde(default)]
    mention_only: bool,
    #[serde(default)]
    group_reply_mode: Option<GroupReplyMode>,
    #[serde(default)]
    ws_url: Option<String>,
    #[serde(default)]
    read_pool_size: Option<usize>,
}

#[derive(Deserialize)]
struct PutWebhookBody {
    #[serde(default)]
    port: u16,
    #[serde(default)]
    secret: Option<String>,
}

#[derive(Deserialize)]
struct PutMattermostBody {
    #[serde(default)]
    url: String,
    #[serde(default)]
    bot_token: Option<String>,
    #[serde(default)]
    channel_id: Option<String>,
    #[serde(default)]
    allowed_users: Vec<String>,
    #[serde(default)]
    thread_replies: Option<bool>,
    #[serde(default)]
    mention_only: Option<bool>,
}

#[derive(Deserialize)]
struct PutNextcloudTalkBody {
    #[serde(default)]
    base_url: String,
    #[serde(default, alias = "app_secret")]
    app_token: Option<String>,
    #[serde(default)]
    webhook_secret: Option<String>,
    #[serde(default)]
    allowed_users: Vec<String>,
    #[serde(default)]
    mention_only: bool,
}

#[derive(Deserialize)]
struct PutEmailBody {
    #[serde(default)]
    imap_host: String,
    #[serde(default = "default_imap_port")]
    imap_port: u16,
    #[serde(default = "default_imap_folder")]
    imap_folder: String,
    #[serde(default)]
    smtp_host: String,
    #[serde(default = "default_smtp_port")]
    smtp_port: u16,
    #[serde(default = "default_true")]
    smtp_tls: bool,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    from_address: String,
    #[serde(default = "default_idle_timeout", alias = "poll_interval_secs")]
    idle_timeout_secs: u64,
    #[serde(default)]
    allowed_senders: Vec<String>,
}

#[derive(Deserialize)]
struct PutIrcBody {
    #[serde(default)]
    server: String,
    #[serde(default = "default_irc_port")]
    port: u16,
    #[serde(default)]
    nickname: String,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    channels: Vec<String>,
    #[serde(default)]
    allowed_users: Vec<String>,
    #[serde(default)]
    mention_only: bool,
    #[serde(default)]
    server_password: Option<String>,
    #[serde(default)]
    nickserv_password: Option<String>,
    #[serde(default)]
    sasl_password: Option<String>,
    #[serde(default)]
    verify_tls: Option<bool>,
}

#[derive(Deserialize)]
struct PutSignalBody {
    #[serde(default = "default_signal_http_url")]
    http_url: String,
    #[serde(default)]
    account: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    cli_path: Option<String>,
    #[serde(default)]
    data_dir: Option<String>,
    #[serde(default)]
    daemon_http_port: Option<u16>,
    #[serde(default)]
    daemon_mode: Option<bool>,
    #[serde(default)]
    group_id: Option<String>,
    #[serde(default)]
    allowed_from: Vec<String>,
    #[serde(default)]
    ignore_attachments: bool,
    #[serde(default)]
    ignore_stories: bool,
    #[serde(default)]
    storm_protection: SignalStormProtectionConfig,
    #[serde(default = "default_signal_startup_timeout_ms")]
    startup_timeout_ms: u64,
    #[serde(default)]
    dm_policy: DmPolicy,
    #[serde(default)]
    group_policy: GroupPolicy,
    #[serde(default)]
    group_allow_from: Vec<String>,
    #[serde(default)]
    mention_only: bool,
}

#[derive(Deserialize)]
struct PutIMessageBody {
    #[serde(default)]
    allowed_contacts: Vec<String>,
    #[serde(default)]
    mention_only: bool,
}

fn parse_body<T: for<'de> Deserialize<'de>>(value: Value, channel: &str) -> Result<T, Box<Response>> {
    serde_json::from_value(value).map_err(|_| Box::new(bad_request(format!("Invalid {channel} configuration payload"))))
}

#[allow(clippy::too_many_lines)]
fn build_channel_value(
    name: &'static str,
    raw: Value,
    existing: &ChannelsConfig,
) -> Result<ChannelConfigValue, Box<Response>> {
    match name {
        "telegram" => {
            let body: PutTelegramBody = parse_body(raw, name)?;
            let bot_token = resolve_required_secret(
                body.bot_token.as_deref(),
                existing.telegram.as_ref().map(|c| c.bot_token.as_str()),
                "telegram.bot_token",
            )?;
            Ok(ChannelConfigValue::Telegram(TelegramConfig {
                bot_token,
                allowed_users: body.allowed_users,
                stream_mode: body.stream_mode,
                draft_update_interval_ms: body.draft_update_interval_ms,
                interrupt_on_new_message: body.interrupt_on_new_message,
                mention_only: body.mention_only,
                group_reply_mode: body.group_reply_mode,
            }))
        }
        "lark" => {
            let body: PutLarkBody = parse_body(raw, name)?;
            let prev = existing.lark.as_ref();
            let app_secret = resolve_required_secret(
                body.app_secret.as_deref(),
                prev.map(|c| c.app_secret.as_str()),
                "lark.app_secret",
            )?;
            let encrypt_key = resolve_optional_secret(
                body.encrypt_key.as_deref(),
                prev.and_then(|c| c.encrypt_key.as_deref()),
                "lark.encrypt_key",
            )?;
            let verification_token = resolve_optional_secret(
                body.verification_token.as_deref(),
                prev.and_then(|c| c.verification_token.as_deref()),
                "lark.verification_token",
            )?;
            Ok(ChannelConfigValue::Lark(LarkConfig {
                app_id: body.app_id.trim().to_string(),
                app_secret,
                encrypt_key,
                verification_token,
                allowed_users: body.allowed_users,
                use_feishu: body.use_feishu,
                receive_mode: body.receive_mode,
                port: body.port,
                mention_only: body.mention_only,
            }))
        }
        "dingtalk" => {
            let body: PutDingTalkBody = parse_body(raw, name)?;
            let client_secret = resolve_required_secret(
                body.client_secret.as_deref(),
                existing.dingtalk.as_ref().map(|c| c.client_secret.as_str()),
                "dingtalk.client_secret",
            )?;
            Ok(ChannelConfigValue::DingTalk(DingTalkConfig {
                client_id: body.client_id.trim().to_string(),
                client_secret,
                allowed_users: body.allowed_users,
                mention_only: body.mention_only,
            }))
        }
        "qq" => {
            let body: PutQQBody = parse_body(raw, name)?;
            let app_secret = resolve_required_secret(
                body.app_secret.as_deref(),
                existing.qq.as_ref().map(|c| c.app_secret.as_str()),
                "qq.app_secret",
            )?;
            Ok(ChannelConfigValue::QQ(QQConfig {
                app_id: body.app_id.trim().to_string(),
                app_secret,
                allowed_users: body.allowed_users,
                mention_only: body.mention_only,
            }))
        }
        "discord" => {
            let body: PutDiscordBody = parse_body(raw, name)?;
            let bot_token = resolve_required_secret(
                body.bot_token.as_deref(),
                existing.discord.as_ref().map(|c| c.bot_token.as_str()),
                "discord.bot_token",
            )?;
            Ok(ChannelConfigValue::Discord(DiscordConfig {
                bot_token,
                guild_id: trim_opt(body.guild_id),
                allowed_users: body.allowed_users,
                listen_to_bots: body.listen_to_bots,
                mention_only: body.mention_only,
                group_reply_mode: body.group_reply_mode,
            }))
        }
        "slack" => {
            let body: PutSlackBody = parse_body(raw, name)?;
            let prev = existing.slack.as_ref();
            let bot_token = resolve_required_secret(
                body.bot_token.as_deref(),
                prev.map(|c| c.bot_token.as_str()),
                "slack.bot_token",
            )?;
            let app_token = resolve_optional_secret(
                body.app_token.as_deref(),
                prev.and_then(|c| c.app_token.as_deref()),
                "slack.app_token",
            )?;
            Ok(ChannelConfigValue::Slack(SlackConfig {
                bot_token,
                app_token,
                channel_id: trim_opt(body.channel_id),
                allowed_users: body.allowed_users,
                mention_only: body.mention_only,
            }))
        }
        "whatsapp" => {
            let body: PutWhatsAppBody = parse_body(raw, name)?;
            let prev = existing.whatsapp.as_ref();
            let access_token = resolve_optional_secret(
                body.access_token.as_deref(),
                prev.and_then(|c| c.access_token.as_deref()),
                "whatsapp.access_token",
            )?;
            let verify_token = resolve_optional_secret(
                body.verify_token.as_deref(),
                prev.and_then(|c| c.verify_token.as_deref()),
                "whatsapp.verify_token",
            )?;
            let app_secret = resolve_optional_secret(
                body.app_secret.as_deref(),
                prev.and_then(|c| c.app_secret.as_deref()),
                "whatsapp.app_secret",
            )?;
            Ok(ChannelConfigValue::WhatsApp(WhatsAppConfig {
                access_token,
                phone_number_id: trim_opt(body.phone_number_id),
                verify_token,
                app_secret,
                session_path: trim_opt(body.session_path),
                pair_phone: trim_opt(body.pair_phone),
                pair_code: trim_opt(body.pair_code),
                allowed_numbers: body.allowed_numbers,
                dm_policy: body.dm_policy,
                group_policy: body.group_policy,
                group_allow_from: body.group_allow_from,
                mention_only: body.mention_only,
                group_reply_mode: body.group_reply_mode,
                ws_url: trim_opt(body.ws_url),
                read_pool_size: body.read_pool_size,
            }))
        }
        "webhook" => {
            let body: PutWebhookBody = parse_body(raw, name)?;
            let secret = resolve_optional_secret(
                body.secret.as_deref(),
                existing.webhook.as_ref().and_then(|c| c.secret.as_deref()),
                "webhook.secret",
            )?;
            Ok(ChannelConfigValue::Webhook(WebhookConfig {
                port: body.port,
                secret,
            }))
        }
        "mattermost" => {
            let body: PutMattermostBody = parse_body(raw, name)?;
            let bot_token = resolve_required_secret(
                body.bot_token.as_deref(),
                existing.mattermost.as_ref().map(|c| c.bot_token.as_str()),
                "mattermost.bot_token",
            )?;
            Ok(ChannelConfigValue::Mattermost(MattermostConfig {
                url: body.url.trim().to_string(),
                bot_token,
                channel_id: trim_opt(body.channel_id),
                allowed_users: body.allowed_users,
                thread_replies: body.thread_replies,
                mention_only: body.mention_only,
            }))
        }
        "nextcloud_talk" => {
            let body: PutNextcloudTalkBody = parse_body(raw, name)?;
            let prev = existing.nextcloud_talk.as_ref();
            let app_token = resolve_required_secret(
                body.app_token.as_deref(),
                prev.map(|c| c.app_token.as_str()),
                "nextcloud_talk.app_token",
            )?;
            let webhook_secret = resolve_optional_secret(
                body.webhook_secret.as_deref(),
                prev.and_then(|c| c.webhook_secret.as_deref()),
                "nextcloud_talk.webhook_secret",
            )?;
            Ok(ChannelConfigValue::NextcloudTalk(NextcloudTalkConfig {
                base_url: body.base_url.trim().to_string(),
                app_token,
                webhook_secret,
                allowed_users: body.allowed_users,
                mention_only: body.mention_only,
            }))
        }
        "email" => {
            let body: PutEmailBody = parse_body(raw, name)?;
            let password = resolve_required_secret(
                body.password.as_deref(),
                existing.email.as_ref().map(|c| c.password.as_str()),
                "email.password",
            )?;
            let username = body.username.trim().to_string();
            let from_address = if body.from_address.trim().is_empty() {
                username.clone()
            } else {
                body.from_address.trim().to_string()
            };
            Ok(ChannelConfigValue::Email(EmailConfig {
                imap_host: body.imap_host.trim().to_string(),
                imap_port: body.imap_port,
                imap_folder: if body.imap_folder.trim().is_empty() {
                    default_imap_folder()
                } else {
                    body.imap_folder.trim().to_string()
                },
                smtp_host: body.smtp_host.trim().to_string(),
                smtp_port: body.smtp_port,
                smtp_tls: body.smtp_tls,
                username,
                password,
                from_address,
                idle_timeout_secs: body.idle_timeout_secs,
                allowed_senders: body.allowed_senders,
            }))
        }
        "irc" => {
            let body: PutIrcBody = parse_body(raw, name)?;
            let prev = existing.irc.as_ref();
            let server_password = resolve_optional_secret(
                body.server_password.as_deref(),
                prev.and_then(|c| c.server_password.as_deref()),
                "irc.server_password",
            )?;
            let nickserv_password = resolve_optional_secret(
                body.nickserv_password.as_deref(),
                prev.and_then(|c| c.nickserv_password.as_deref()),
                "irc.nickserv_password",
            )?;
            let sasl_password = resolve_optional_secret(
                body.sasl_password.as_deref(),
                prev.and_then(|c| c.sasl_password.as_deref()),
                "irc.sasl_password",
            )?;
            Ok(ChannelConfigValue::Irc(IrcConfig {
                server: body.server.trim().to_string(),
                port: body.port,
                nickname: body.nickname.trim().to_string(),
                username: trim_opt(body.username),
                channels: body.channels,
                allowed_users: body.allowed_users,
                mention_only: body.mention_only,
                server_password,
                nickserv_password,
                sasl_password,
                verify_tls: body.verify_tls,
            }))
        }
        "signal" => {
            let body: PutSignalBody = parse_body(raw, name)?;
            Ok(ChannelConfigValue::Signal(SignalConfig {
                http_url: if body.http_url.trim().is_empty() {
                    default_signal_http_url()
                } else {
                    body.http_url.trim().to_string()
                },
                account: body.account.trim().to_string(),
                mode: trim_opt(body.mode),
                cli_path: trim_opt(body.cli_path),
                data_dir: trim_opt(body.data_dir),
                daemon_http_port: body.daemon_http_port,
                daemon_mode: body.daemon_mode,
                group_id: trim_opt(body.group_id),
                allowed_from: body.allowed_from,
                ignore_attachments: body.ignore_attachments,
                ignore_stories: body.ignore_stories,
                storm_protection: body.storm_protection,
                startup_timeout_ms: body.startup_timeout_ms,
                dm_policy: body.dm_policy,
                group_policy: body.group_policy,
                group_allow_from: body.group_allow_from,
                mention_only: body.mention_only,
            }))
        }
        "imessage" => {
            let body: PutIMessageBody = parse_body(raw, name)?;
            Ok(ChannelConfigValue::IMessage(IMessageConfig {
                allowed_contacts: body.allowed_contacts,
                mention_only: body.mention_only,
            }))
        }
        _ => Err(Box::new(unknown_channel_response())),
    }
}

// ── Route handlers ────────────────────────────────────────────────────────────

/// `GET /api/channels/config`
pub(super) async fn get_channels_config(State(state): State<AppState>) -> Response {
    let desired = state.config.desired();
    let running = state.config.load_full();
    let revision = ConfigTransactions::base_revision(&desired).unwrap_or_default();
    let channels = EXTERNAL_IM_CHANNELS
        .iter()
        .copied()
        .map(|name| build_entry(name, &desired.config.channels_config, &running.channels_config))
        .collect();
    Json(ChannelsConfigListResponse { revision, channels }).into_response()
}

/// `PUT /api/channels/config/{name}`
pub(super) async fn put_channel_config(
    State(state): State<AppState>,
    Path(raw_name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(name) = canonical_channel_name(&raw_name) else {
        return unknown_channel_response();
    };
    let write = match write_of(&uri, &headers) {
        Ok(write) => write,
        Err(refused) => return *refused,
    };
    let desired = state.config.desired();
    let current_revision = ConfigTransactions::base_revision(&desired).unwrap_or_default();
    if let Some(expected) = write.if_match()
        && expected != current_revision
    {
        return manage::manage_error_response(
            ManageError::Transaction(ConfigTransactionError::Conflict(ConfigRevisionConflict {
                expected: expected.to_string(),
                actual: current_revision,
            })),
            None,
            &manage::verbatim,
        );
    }

    let raw_json = match serde_json::from_slice::<Value>(&body) {
        Ok(value) if value.is_object() => value,
        _ => {
            return error_response(StatusCode::BAD_REQUEST, "Request body must be a valid JSON object");
        }
    };
    let incoming_secrets = crate::config::secret_paths::scan(&raw_json);
    let created = !is_channel_configured(&desired.config.channels_config, name);
    let channel_value = match build_channel_value(name, raw_json, &desired.config.channels_config) {
        Ok(value) => value,
        Err(refused) => return *refused,
    };

    let change = ManagedChange::PutChannel {
        name: name.to_string(),
        value: Box::new(channel_value),
    };
    if let Err(error) = manage::commit_as_owner(&state, &change, &write).await {
        return manage::manage_error_response(error, None, &|message: &str| incoming_secrets.scrub(message));
    }

    let updated = state.config.desired();
    let running = state.config.load_full();
    let revision = ConfigTransactions::base_revision(&updated).unwrap_or_default();
    let channel = build_entry(name, &updated.config.channels_config, &running.channels_config);
    let status = if created { StatusCode::CREATED } else { StatusCode::OK };
    (
        status,
        Json(PutChannelConfigResponse {
            revision,
            channel,
            restart_required: true,
        }),
    )
        .into_response()
}

/// `DELETE /api/channels/config/{name}`
pub(super) async fn delete_channel_config(
    State(state): State<AppState>,
    Path(raw_name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(name) = canonical_channel_name(&raw_name) else {
        return unknown_channel_response();
    };
    let write = match write_of(&uri, &headers) {
        Ok(write) => write,
        Err(refused) => return *refused,
    };
    let desired = state.config.desired();
    let current_revision = ConfigTransactions::base_revision(&desired).unwrap_or_default();
    if let Some(expected) = write.if_match()
        && expected != current_revision
    {
        return manage::manage_error_response(
            ManageError::Transaction(ConfigTransactionError::Conflict(ConfigRevisionConflict {
                expected: expected.to_string(),
                actual: current_revision,
            })),
            None,
            &manage::verbatim,
        );
    }

    let change = ManagedChange::RemoveChannel { name: name.to_string() };
    if let Err(error) = manage::commit_as_owner(&state, &change, &write).await {
        return manage::manage_error_response(error, None, &manage::verbatim);
    }

    let updated = state.config.desired();
    let revision = ConfigTransactions::base_revision(&updated).unwrap_or_default();
    (
        StatusCode::OK,
        Json(DeleteChannelConfigResponse {
            revision,
            name,
            configured: false,
            restart_required: true,
        }),
    )
        .into_response()
}

#[cfg(test)]
mod tests;
