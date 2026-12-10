//! [`DiscordChannel`] constructor, REST v10 outbound client, and typing indicator manager.

use super::gateway::{ResumeCursor, run_gateway_session};
use super::text::{decode_bot_snowflake_from_token, partition_discord_message};
use crate::channels::activity::LivenessModel;
use crate::channels::traits::{Channel, ChannelMessage, SendMessage};
use crate::config::GroupReplyMode;
use anyhow::{Result, bail};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const DISCORD_REST_BASE: &str = "https://discord.com/api/v10";
const DEFAULT_GATEWAY_URL: &str = "wss://gateway.discord.gg";
/// Discord's default 41.25 s heartbeat cycle + ACK window fits comfortably within 90 s.
const GATEWAY_SILENCE_BUDGET_SECS: u64 = 90;
const CHUNK_PACING_MS: u64 = 500;
const TYPING_REFRESH_SECS: u64 = 8;
const TYPING_AUTO_EXPIRE_SECS: u64 = 60;
const MAX_CONCURRENT_TYPING_TASKS: usize = 20;

#[derive(Debug, Deserialize)]
struct GatewayBotDiscovery {
    url: Option<String>,
}

/// Discord channel integration using Gateway v10 WebSockets for inbound events
/// and REST API v10 for outbound replies and typing indicators.
pub struct DiscordChannel {
    token: String,
    guild_filter: Option<String>,
    permitted_users: Vec<String>,
    accept_bot_authors: bool,
    reply_mode: GroupReplyMode,
    active_typing: Mutex<HashMap<String, JoinHandle<()>>>,
}

impl DiscordChannel {
    /// Construct a new [`DiscordChannel`].
    ///
    /// `mention_only` seeds the initial [`GroupReplyMode`] (`MentionOnly` vs `Off`)
    /// and may be overridden with [`Self::with_group_reply_mode`].
    #[must_use]
    pub fn new(
        bot_token: String,
        guild_id: Option<String>,
        allowed_users: Vec<String>,
        listen_to_bots: bool,
        mention_only: bool,
    ) -> Self {
        Self {
            token: bot_token,
            guild_filter: guild_id,
            permitted_users: allowed_users,
            accept_bot_authors: listen_to_bots,
            reply_mode: GroupReplyMode::resolve(None, mention_only),
            active_typing: Mutex::new(HashMap::new()),
        }
    }

    /// Override the resolved group reply mode (`Off`, `MentionOnly`, or `Smart`).
    #[must_use]
    pub const fn with_group_reply_mode(mut self, mode: GroupReplyMode) -> Self {
        self.reply_mode = mode;
        self
    }

    fn build_http_client() -> reqwest::Client {
        match crate::config::build_runtime_proxy_client("channel.discord") {
            Ok(client) => client,
            Err(err) => {
                tracing::error!(error = %err, "failed to build proxy client for channel.discord; using direct client");
                reqwest::Client::new()
            }
        }
    }

    fn auth_header_value(&self) -> String {
        format!("Bot {}", self.token)
    }

    async fn discover_gateway_url(&self, client: &reqwest::Client) -> Result<String> {
        let endpoint = format!("{DISCORD_REST_BASE}/gateway/bot");
        let resp = client
            .get(&endpoint)
            .header("Authorization", self.auth_header_value())
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        if !resp.status().is_success() {
            let status = resp.status();
            bail!("Discord gateway discovery failed with HTTP {status}");
        }

        let payload: GatewayBotDiscovery = resp.json().await.map_err(reqwest::Error::without_url)?;
        Ok(payload.url.unwrap_or_else(|| DEFAULT_GATEWAY_URL.to_string()))
    }
}

#[async_trait]
impl Channel for DiscordChannel {
    fn name(&self) -> &str {
        "discord"
    }

    fn liveness_expectation(&self) -> LivenessModel {
        LivenessModel::Bounded(Duration::from_secs(GATEWAY_SILENCE_BUDGET_SECS))
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        let target_channel = message
            .thread_ts
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or(message.recipient.as_str());

        let endpoint = format!("{DISCORD_REST_BASE}/channels/{target_channel}/messages");
        let auth_header = self.auth_header_value();
        let client = Self::build_http_client();
        let parts = partition_discord_message(&message.content);
        let last_idx = parts.len().saturating_sub(1);

        for (idx, part) in parts.iter().enumerate() {
            let resp = client
                .post(&endpoint)
                .header("Authorization", &auth_header)
                .json(&json!({ "content": part }))
                .send()
                .await
                .map_err(reqwest::Error::without_url)?;

            let status = resp.status();
            if !status.is_success() {
                let detail = resp
                    .text()
                    .await
                    .map_err(reqwest::Error::without_url)
                    .unwrap_or_else(|err| format!("<unreadable body: {err}>"));
                bail!("Discord message delivery failed ({status}): {detail}");
            }

            if idx < last_idx {
                tokio::time::sleep(Duration::from_millis(CHUNK_PACING_MS)).await;
            }
        }

        Ok(())
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        let client = Self::build_http_client();
        let gateway_base = self.discover_gateway_url(&client).await?;
        let token_bot_id = decode_bot_snowflake_from_token(&self.token).unwrap_or_default();
        let mut resume_cursor = ResumeCursor::default();

        let _should_reconnect = run_gateway_session(
            &gateway_base,
            &self.token,
            &token_bot_id,
            self.guild_filter.as_deref(),
            &self.permitted_users,
            self.accept_bot_authors,
            self.reply_mode,
            &mut resume_cursor,
            &tx,
        )
        .await?;

        Ok(())
    }

    async fn health_check(&self) -> bool {
        let endpoint = format!("{DISCORD_REST_BASE}/users/@me");
        Self::build_http_client()
            .get(&endpoint)
            .header("Authorization", self.auth_header_value())
            .send()
            .await
            .is_ok_and(|resp| resp.status().is_success())
    }

    async fn start_typing(&self, recipient: &str) -> Result<()> {
        self.stop_typing(recipient).await?;

        if self.active_typing.lock().len() >= MAX_CONCURRENT_TYPING_TASKS {
            tracing::warn!("Discord: typing indicator capacity reached; skipping new indicator");
            return Ok(());
        }

        let client = Self::build_http_client();
        let auth = self.auth_header_value();
        let endpoint = format!("{DISCORD_REST_BASE}/channels/{recipient}/typing");

        let worker = tokio::spawn(async move {
            let stop_at = tokio::time::Instant::now() + Duration::from_secs(TYPING_AUTO_EXPIRE_SECS);
            loop {
                if tokio::time::Instant::now() >= stop_at {
                    break;
                }
                if let Err(err) = client.post(&endpoint).header("Authorization", &auth).send().await {
                    let scrubbed = err.without_url();
                    tracing::debug!(error = %scrubbed, "Discord typing request failed");
                }
                tokio::time::sleep(Duration::from_secs(TYPING_REFRESH_SECS)).await;
            }
        });

        self.active_typing.lock().insert(recipient.to_string(), worker);
        Ok(())
    }

    async fn stop_typing(&self, recipient: &str) -> Result<()> {
        let existing = self.active_typing.lock().remove(recipient);
        if let Some(worker) = existing {
            worker.abort();
        }
        Ok(())
    }
}

impl Drop for DiscordChannel {
    fn drop(&mut self) {
        for (_channel, handle) in self.active_typing.get_mut().drain() {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::gateway::user_passes_allowlist;
    use super::*;

    #[test]
    fn discord_channel_metadata_and_allowlist_rules() {
        let closed = DiscordChannel::new("tok".into(), None, Vec::new(), false, false);
        assert_eq!(closed.name(), "discord");
        assert_eq!(
            closed.liveness_expectation(),
            LivenessModel::Bounded(Duration::from_secs(90))
        );
        assert!(!user_passes_allowlist(&closed.permitted_users, "111"));

        let wildcard = DiscordChannel::new("tok".into(), None, vec!["*".into()], false, false);
        assert!(user_passes_allowlist(&wildcard.permitted_users, "111"));
        assert!(!user_passes_allowlist(&wildcard.permitted_users, ""));

        let explicit = DiscordChannel::new("tok".into(), Some("G9".into()), vec!["111".into()], true, true)
            .with_group_reply_mode(GroupReplyMode::Smart);
        assert!(user_passes_allowlist(&explicit.permitted_users, "111"));
        assert!(!user_passes_allowlist(&explicit.permitted_users, "222"));
        assert_eq!(explicit.reply_mode, GroupReplyMode::Smart);
    }

    #[tokio::test]
    async fn typing_tasks_register_replace_and_clean_up_independently() {
        let ch = DiscordChannel::new("tok".into(), None, Vec::new(), false, false);
        assert!(ch.active_typing.lock().is_empty());

        ch.start_typing("chan_a").await.expect("test: start chan_a");
        ch.start_typing("chan_b").await.expect("test: start chan_b");
        assert_eq!(ch.active_typing.lock().len(), 2);

        ch.stop_typing("chan_a").await.expect("test: stop chan_a");
        assert_eq!(ch.active_typing.lock().len(), 1);
        assert!(ch.active_typing.lock().contains_key("chan_b"));

        // Idempotent second stop
        ch.stop_typing("chan_a").await.expect("test: idempotent stop");
        ch.stop_typing("chan_b").await.expect("test: stop chan_b");
        assert!(ch.active_typing.lock().is_empty());
    }
}
