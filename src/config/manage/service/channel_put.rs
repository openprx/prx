//! The [`ManagedChange::PutChannel`](super::ManagedChange::PutChannel) and
//! [`ManagedChange::RemoveChannel`](super::ManagedChange::RemoveChannel)
//! apply logic for external IM channels under `channels_config`.

use super::ManageError;
use crate::channels::email_channel::EmailConfig;
use crate::config::Config;
use crate::config::schema::{
    DingTalkConfig, DiscordConfig, IMessageConfig, IrcConfig, LarkConfig, MattermostConfig, NextcloudTalkConfig,
    QQConfig, SignalConfig, SlackConfig, TelegramConfig, WebhookConfig, WhatsAppConfig,
};

/// Canonical external IM channel names exposed by the structured channel
/// configuration management API.
pub const EXTERNAL_IM_CHANNELS: &[&str] = &[
    "telegram",
    "lark",
    "dingtalk",
    "qq",
    "discord",
    "slack",
    "whatsapp",
    "webhook",
    "mattermost",
    "nextcloud_talk",
    "email",
    "irc",
    "signal",
    "imessage",
];

/// Typed external IM channel configuration payload for
/// [`ManagedChange::PutChannel`](super::ManagedChange::PutChannel).
#[derive(Clone)]
pub enum ChannelConfigValue {
    Telegram(TelegramConfig),
    Lark(LarkConfig),
    DingTalk(DingTalkConfig),
    QQ(QQConfig),
    Discord(DiscordConfig),
    Slack(SlackConfig),
    WhatsApp(WhatsAppConfig),
    Webhook(WebhookConfig),
    Mattermost(MattermostConfig),
    NextcloudTalk(NextcloudTalkConfig),
    Email(EmailConfig),
    Irc(IrcConfig),
    Signal(SignalConfig),
    IMessage(IMessageConfig),
}

impl std::fmt::Debug for ChannelConfigValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ChannelConfigValue::{}", self.channel_name())
    }
}

impl ChannelConfigValue {
    /// Canonical lowercase `snake_case` channel name for this variant.
    #[must_use]
    pub const fn channel_name(&self) -> &'static str {
        match self {
            Self::Telegram(_) => "telegram",
            Self::Lark(_) => "lark",
            Self::DingTalk(_) => "dingtalk",
            Self::QQ(_) => "qq",
            Self::Discord(_) => "discord",
            Self::Slack(_) => "slack",
            Self::WhatsApp(_) => "whatsapp",
            Self::Webhook(_) => "webhook",
            Self::Mattermost(_) => "mattermost",
            Self::NextcloudTalk(_) => "nextcloud_talk",
            Self::Email(_) => "email",
            Self::Irc(_) => "irc",
            Self::Signal(_) => "signal",
            Self::IMessage(_) => "imessage",
        }
    }
}

fn require_non_empty(value: &str, field: &str) -> Result<(), ManageError> {
    if value.trim().is_empty() {
        return Err(ManageError::Invalid(format!("{field} must not be empty")));
    }
    Ok(())
}

fn has_non_empty(value: Option<&str>) -> bool {
    value.is_some_and(|raw| !raw.trim().is_empty())
}

fn validate_channel_value(value: &ChannelConfigValue) -> Result<(), ManageError> {
    match value {
        ChannelConfigValue::Telegram(cfg) => {
            require_non_empty(&cfg.bot_token, "telegram.bot_token")?;
        }
        ChannelConfigValue::Lark(cfg) => {
            require_non_empty(&cfg.app_id, "lark.app_id")?;
            require_non_empty(&cfg.app_secret, "lark.app_secret")?;
            if cfg.port == Some(0) {
                return Err(ManageError::Invalid("lark.port must be greater than 0".into()));
            }
            cfg.validate()
                .map_err(|error| ManageError::Invalid(error.to_string()))?;
        }
        ChannelConfigValue::DingTalk(cfg) => {
            require_non_empty(&cfg.client_id, "dingtalk.client_id")?;
            require_non_empty(&cfg.client_secret, "dingtalk.client_secret")?;
        }
        ChannelConfigValue::QQ(cfg) => {
            require_non_empty(&cfg.app_id, "qq.app_id")?;
            require_non_empty(&cfg.app_secret, "qq.app_secret")?;
        }
        ChannelConfigValue::Discord(cfg) => {
            require_non_empty(&cfg.bot_token, "discord.bot_token")?;
        }
        ChannelConfigValue::Slack(cfg) => {
            require_non_empty(&cfg.bot_token, "slack.bot_token")?;
        }
        ChannelConfigValue::WhatsApp(cfg) => {
            if cfg.read_pool_size == Some(0) {
                return Err(ManageError::Invalid(
                    "whatsapp.read_pool_size must be greater than 0".into(),
                ));
            }
            let has_cloud_id = has_non_empty(cfg.phone_number_id.as_deref());
            let has_web_session = has_non_empty(cfg.session_path.as_deref());
            if !has_cloud_id && !has_web_session {
                return Err(ManageError::Invalid(
                    "whatsapp requires either phone_number_id (Cloud API mode) or session_path (Web mode)".into(),
                ));
            }
            if has_cloud_id {
                if !has_non_empty(cfg.access_token.as_deref()) {
                    return Err(ManageError::Invalid(
                        "whatsapp.access_token is required when phone_number_id is set".into(),
                    ));
                }
                if !has_non_empty(cfg.verify_token.as_deref()) {
                    return Err(ManageError::Invalid(
                        "whatsapp.verify_token is required when phone_number_id is set".into(),
                    ));
                }
            }
        }
        ChannelConfigValue::Webhook(cfg) => {
            if cfg.port == 0 {
                return Err(ManageError::Invalid("webhook.port must be greater than 0".into()));
            }
        }
        ChannelConfigValue::Mattermost(cfg) => {
            require_non_empty(&cfg.url, "mattermost.url")?;
            require_non_empty(&cfg.bot_token, "mattermost.bot_token")?;
        }
        ChannelConfigValue::NextcloudTalk(cfg) => {
            require_non_empty(&cfg.base_url, "nextcloud_talk.base_url")?;
            require_non_empty(&cfg.app_token, "nextcloud_talk.app_token")?;
        }
        ChannelConfigValue::Email(cfg) => {
            require_non_empty(&cfg.imap_host, "email.imap_host")?;
            require_non_empty(&cfg.smtp_host, "email.smtp_host")?;
            require_non_empty(&cfg.username, "email.username")?;
            require_non_empty(&cfg.password, "email.password")?;
            if cfg.imap_port == 0 {
                return Err(ManageError::Invalid("email.imap_port must be greater than 0".into()));
            }
            if cfg.smtp_port == 0 {
                return Err(ManageError::Invalid("email.smtp_port must be greater than 0".into()));
            }
        }
        ChannelConfigValue::Irc(cfg) => {
            require_non_empty(&cfg.server, "irc.server")?;
            require_non_empty(&cfg.nickname, "irc.nickname")?;
            if cfg.port == 0 {
                return Err(ManageError::Invalid("irc.port must be greater than 0".into()));
            }
        }
        ChannelConfigValue::Signal(cfg) => {
            require_non_empty(&cfg.account, "signal.account")?;
            if cfg.daemon_http_port == Some(0) {
                return Err(ManageError::Invalid(
                    "signal.daemon_http_port must be greater than 0".into(),
                ));
            }
        }
        ChannelConfigValue::IMessage(_) => {}
    }
    Ok(())
}

/// Apply `PutChannel` onto `next.channels_config` after validating all required
/// fields and channel invariants.
pub(super) fn put_channel(next: &mut Config, name: &str, value: &ChannelConfigValue) -> Result<(), ManageError> {
    if name != value.channel_name() {
        return Err(ManageError::Invalid(format!(
            "channel name does not match configuration payload variant `{}`",
            value.channel_name()
        )));
    }
    validate_channel_value(value)?;
    match value {
        ChannelConfigValue::Telegram(cfg) => next.channels_config.telegram = Some(cfg.clone()),
        ChannelConfigValue::Lark(cfg) => next.channels_config.lark = Some(cfg.clone()),
        ChannelConfigValue::DingTalk(cfg) => next.channels_config.dingtalk = Some(cfg.clone()),
        ChannelConfigValue::QQ(cfg) => next.channels_config.qq = Some(cfg.clone()),
        ChannelConfigValue::Discord(cfg) => next.channels_config.discord = Some(cfg.clone()),
        ChannelConfigValue::Slack(cfg) => next.channels_config.slack = Some(cfg.clone()),
        ChannelConfigValue::WhatsApp(cfg) => next.channels_config.whatsapp = Some(cfg.clone()),
        ChannelConfigValue::Webhook(cfg) => next.channels_config.webhook = Some(cfg.clone()),
        ChannelConfigValue::Mattermost(cfg) => next.channels_config.mattermost = Some(cfg.clone()),
        ChannelConfigValue::NextcloudTalk(cfg) => next.channels_config.nextcloud_talk = Some(cfg.clone()),
        ChannelConfigValue::Email(cfg) => next.channels_config.email = Some(cfg.clone()),
        ChannelConfigValue::Irc(cfg) => next.channels_config.irc = Some(cfg.clone()),
        ChannelConfigValue::Signal(cfg) => next.channels_config.signal = Some(cfg.clone()),
        ChannelConfigValue::IMessage(cfg) => next.channels_config.imessage = Some(cfg.clone()),
    }
    Ok(())
}

/// Apply `RemoveChannel` onto `next.channels_config`.
pub(super) fn remove_channel(next: &mut Config, name: &str) -> Result<(), ManageError> {
    match name {
        "telegram" => next.channels_config.telegram = None,
        "lark" => next.channels_config.lark = None,
        "dingtalk" => next.channels_config.dingtalk = None,
        "qq" => next.channels_config.qq = None,
        "discord" => next.channels_config.discord = None,
        "slack" => next.channels_config.slack = None,
        "whatsapp" => next.channels_config.whatsapp = None,
        "webhook" => next.channels_config.webhook = None,
        "mattermost" => next.channels_config.mattermost = None,
        "nextcloud_talk" => next.channels_config.nextcloud_talk = None,
        "email" => next.channels_config.email = None,
        "irc" => next.channels_config.irc = None,
        "signal" => next.channels_config.signal = None,
        "imessage" => next.channels_config.imessage = None,
        _ => return Err(ManageError::NotFound("channel".into())),
    }
    Ok(())
}
