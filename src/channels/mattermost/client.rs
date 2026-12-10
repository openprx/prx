//! Mattermost REST API v4 polling transport, typing loop, and `Channel` implementation.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::mentions::extract_mentioned_body;
use crate::channels::activity::LivenessModel;
use crate::channels::traits::{Channel, ChannelMessage, ChatKind, SendMessage};

const POLL_CADENCE_SECS: u64 = 3;
const LIVENESS_SLACK_SECS: u64 = 30;
const TYPING_REFRESH_SECS: u64 = 4;

fn current_epoch_millis() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(millis).unwrap_or(i64::MAX)
}

fn split_channel_and_thread(target: &str) -> (&str, Option<&str>) {
    match target.split_once(':') {
        Some((chan, root)) if !root.is_empty() => (chan, Some(root)),
        Some((chan, _)) => (chan, None),
        None => (target, None),
    }
}

/// Mattermost channel adapter backed by REST API v4 post polling and threaded post creation.
pub struct MattermostChannel {
    server_root: String,
    bot_token: String,
    watched_channel_id: Option<String>,
    permitted_users: Vec<String>,
    reply_in_threads: bool,
    require_mention: bool,
    active_typing_worker: Mutex<Option<JoinHandle<()>>>,
}

impl MattermostChannel {
    /// Construct a Mattermost REST v4 adapter.
    #[must_use]
    pub fn new(
        base_url: String,
        bot_token: String,
        channel_id: Option<String>,
        allowed_users: Vec<String>,
        thread_replies: bool,
        mention_only: bool,
    ) -> Self {
        Self {
            server_root: base_url.trim_end_matches('/').to_owned(),
            bot_token,
            watched_channel_id: channel_id,
            permitted_users: allowed_users,
            reply_in_threads: thread_replies,
            require_mention: mention_only,
            active_typing_worker: Mutex::new(None),
        }
    }

    fn build_http_client() -> reqwest::Client {
        crate::config::build_runtime_proxy_client("channel.mattermost").unwrap_or_else(|err| {
            tracing::error!("proxy setup failed for channel.mattermost, using direct client: {err}");
            reqwest::Client::new()
        })
    }

    fn allows_user(&self, user_id: &str) -> bool {
        self.permitted_users
            .iter()
            .any(|entry| entry == "*" || entry == user_id)
    }

    async fn query_bot_profile(&self) -> (String, String) {
        let endpoint = format!("{}/api/v4/users/me", self.server_root);
        let profile: Option<serde_json::Value> = match Self::build_http_client()
            .get(&endpoint)
            .bearer_auth(&self.bot_token)
            .send()
            .await
        {
            Ok(resp) => resp.json().await.ok(),
            Err(_) => None,
        };

        let user_id = profile
            .as_ref()
            .and_then(|doc| doc.get("id"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let handle = profile
            .as_ref()
            .and_then(|doc| doc.get("username"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();

        (user_id, handle)
    }

    fn evaluate_post(
        &self,
        post: &serde_json::Value,
        bot_id: &str,
        bot_handle: &str,
        watermark_ms: i64,
        channel_id: &str,
    ) -> Option<ChannelMessage> {
        let post_id = post.get("id").and_then(serde_json::Value::as_str).unwrap_or_default();
        let author_id = post
            .get("user_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let raw_body = post
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let created_ms = post.get("create_at").and_then(serde_json::Value::as_i64).unwrap_or(0);
        let thread_root = post
            .get("root_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();

        if author_id == bot_id || created_ms <= watermark_ms || raw_body.is_empty() {
            return None;
        }

        if !self.allows_user(author_id) {
            tracing::warn!(author_id, "Mattermost adapter dropped post from unauthorized user");
            return None;
        }

        let content = if self.require_mention {
            extract_mentioned_body(raw_body, bot_id, bot_handle, post)?
        } else {
            raw_body.to_owned()
        };

        let reply_target = if !thread_root.is_empty() {
            format!("{channel_id}:{thread_root}")
        } else if self.reply_in_threads {
            format!("{channel_id}:{post_id}")
        } else {
            channel_id.to_owned()
        };

        let created_secs = u64::try_from(created_ms.max(0) / 1_000).unwrap_or(0);

        Some(ChannelMessage {
            id: format!("mattermost_{post_id}"),
            sender: author_id.to_owned(),
            reply_target,
            content,
            channel: "mattermost".to_owned(),
            timestamp: created_secs,
            chat_kind: ChatKind::Dm,
            ..ChannelMessage::default()
        })
    }
}

#[async_trait]
impl Channel for MattermostChannel {
    fn name(&self) -> &str {
        "mattermost"
    }

    fn liveness_expectation(&self) -> LivenessModel {
        LivenessModel::Bounded(Duration::from_secs(POLL_CADENCE_SECS + LIVENESS_SLACK_SECS))
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        let (target_channel, root_post_id) = split_channel_and_thread(&message.recipient);
        let mut payload = json!({
            "channel_id": target_channel,
            "message": message.content,
        });

        if let Some(root_id) = root_post_id {
            if let Some(map) = payload.as_object_mut() {
                map.insert("root_id".to_owned(), serde_json::Value::String(root_id.to_owned()));
            }
        }

        let endpoint = format!("{}/api/v4/posts", self.server_root);
        let response = Self::build_http_client()
            .post(&endpoint)
            .bearer_auth(&self.bot_token)
            .json(&payload)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let detail = response
                .text()
                .await
                .unwrap_or_else(|err| format!("<unreadable body: {err}>"));
            bail!("Mattermost post creation failed ({status}): {detail}");
        }

        Ok(())
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        let channel_id = self
            .watched_channel_id
            .clone()
            .ok_or_else(|| anyhow!("Mattermost channel_id must be configured to listen"))?;

        let (bot_id, bot_handle) = self.query_bot_profile().await;
        let mut watermark_ms = current_epoch_millis();

        tracing::info!(channel_id = %channel_id, "Mattermost polling listener started");

        loop {
            tokio::time::sleep(Duration::from_secs(POLL_CADENCE_SECS)).await;

            let endpoint = format!("{}/api/v4/channels/{channel_id}/posts", self.server_root);
            let response = match Self::build_http_client()
                .get(&endpoint)
                .bearer_auth(&self.bot_token)
                .query(&[("since", watermark_ms.to_string())])
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(err) => {
                    tracing::warn!("Mattermost posts poll request failed: {err}");
                    continue;
                }
            };

            let envelope: serde_json::Value = match response.json().await {
                Ok(doc) => doc,
                Err(err) => {
                    tracing::warn!("Mattermost posts response JSON decode failed: {err}");
                    continue;
                }
            };

            crate::channels::activity::record_upstream(self.name());

            let Some(posts_map) = envelope.get("posts").and_then(serde_json::Value::as_object) else {
                continue;
            };

            let mut ordered_posts: Vec<&serde_json::Value> = posts_map.values().collect();
            ordered_posts.sort_by_key(|item| item.get("create_at").and_then(serde_json::Value::as_i64).unwrap_or(0));

            for post in ordered_posts {
                let candidate = self.evaluate_post(post, &bot_id, &bot_handle, watermark_ms, &channel_id);
                let post_ts = post
                    .get("create_at")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(watermark_ms);
                watermark_ms = watermark_ms.max(post_ts);

                if let Some(inbound) = candidate {
                    if tx.send(inbound).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }

    async fn health_check(&self) -> bool {
        let endpoint = format!("{}/api/v4/users/me", self.server_root);
        Self::build_http_client()
            .get(&endpoint)
            .bearer_auth(&self.bot_token)
            .send()
            .await
            .is_ok_and(|resp| resp.status().is_success())
    }

    async fn start_typing(&self, recipient: &str) -> Result<()> {
        self.stop_typing(recipient).await?;

        let http = Self::build_http_client();
        let bearer = self.bot_token.clone();
        let endpoint = format!("{}/api/v4/users/me/typing", self.server_root);
        let (chan_raw, parent_raw) = split_channel_and_thread(recipient);
        let target_channel = chan_raw.to_owned();
        let parent_post = parent_raw.map(str::to_owned);

        let worker = tokio::spawn(async move {
            loop {
                let mut payload = json!({ "channel_id": target_channel });
                if let Some(ref pid) = parent_post {
                    if let Some(map) = payload.as_object_mut() {
                        map.insert("parent_id".to_owned(), json!(pid));
                    }
                }

                if let Ok(resp) = http.post(&endpoint).bearer_auth(&bearer).json(&payload).send().await {
                    if !resp.status().is_success() {
                        tracing::debug!(status = %resp.status(), "Mattermost typing heartbeat returned non-2xx");
                    }
                }

                tokio::time::sleep(Duration::from_secs(TYPING_REFRESH_SECS)).await;
            }
        });

        *self.active_typing_worker.lock() = Some(worker);
        Ok(())
    }

    async fn stop_typing(&self, _recipient: &str) -> Result<()> {
        let existing = self.active_typing_worker.lock().take();
        if let Some(worker) = existing {
            worker.abort();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_adapter(allowed: &[&str], thread_replies: bool, mention_only: bool) -> MattermostChannel {
        MattermostChannel::new(
            "https://mm.example.com/".to_owned(),
            "mm-token".to_owned(),
            Some("chan_main".to_owned()),
            allowed.iter().map(|s| (*s).to_owned()).collect(),
            thread_replies,
            mention_only,
        )
    }

    #[test]
    fn normalizes_base_url_and_checks_allowlist() {
        let adapter = build_adapter(&["usr_1"], true, false);
        assert_eq!(adapter.name(), "mattermost");
        assert_eq!(adapter.server_root, "https://mm.example.com");
        assert!(adapter.allows_user("usr_1"));
        assert!(!adapter.allows_user("usr_2"));

        let open = build_adapter(&["*"], false, false);
        assert!(open.allows_user("anyone"));
    }

    #[test]
    fn post_evaluator_routes_threads_and_filters_self_or_stale_posts() {
        let threaded = build_adapter(&["*"], true, false);
        let top_level = json!({
            "id": "p_100",
            "user_id": "u_alice",
            "message": "check build",
            "create_at": 1_700_000_500_000_i64,
            "root_id": ""
        });
        let msg = threaded
            .evaluate_post(&top_level, "u_bot", "prxbot", 1_700_000_000_000_i64, "c_dev")
            .expect("test: top-level post accepted");
        assert_eq!(msg.id, "mattermost_p_100");
        assert_eq!(msg.sender, "u_alice");
        assert_eq!(msg.content, "check build");
        assert_eq!(msg.reply_target, "c_dev:p_100");
        assert_eq!(msg.timestamp, 1_700_000_500);

        let unthreaded = build_adapter(&["*"], false, false);
        let flat_msg = unthreaded
            .evaluate_post(&top_level, "u_bot", "prxbot", 1_700_000_000_000_i64, "c_dev")
            .expect("test: unthreaded post accepted");
        assert_eq!(
            flat_msg.reply_target, "c_dev",
            "top-level post with thread_replies=false must target channel root"
        );

        let in_existing_thread = json!({
            "id": "p_101",
            "user_id": "u_alice",
            "message": "follow-up",
            "create_at": 1_700_000_600_000_i64,
            "root_id": "p_root_1"
        });
        let kept_thread = unthreaded
            .evaluate_post(&in_existing_thread, "u_bot", "prxbot", 1_700_000_000_000_i64, "c_dev")
            .expect("test: existing thread reply accepted");
        assert_eq!(
            kept_thread.reply_target, "c_dev:p_root_1",
            "existing thread root_id must always stay threaded"
        );

        let self_post = json!({
            "id": "p_102",
            "user_id": "u_bot",
            "message": "bot echo",
            "create_at": 1_700_000_700_000_i64
        });
        assert!(
            threaded
                .evaluate_post(&self_post, "u_bot", "prxbot", 1_700_000_000_000_i64, "c_dev")
                .is_none(),
            "bot's own posts must be skipped"
        );

        assert!(
            threaded
                .evaluate_post(&top_level, "u_bot", "prxbot", 1_700_000_500_000_i64, "c_dev")
                .is_none(),
            "posts at or older than watermark must be skipped"
        );
    }

    #[test]
    fn mention_only_mode_filters_unmentioned_and_strips_bot_handle() {
        let mention_only = build_adapter(&["*"], true, true);
        let unmentioned = json!({
            "id": "p_200",
            "user_id": "u_1",
            "message": "general chatter",
            "create_at": 1_700_000_500_000_i64,
            "root_id": ""
        });
        assert!(
            mention_only
                .evaluate_post(&unmentioned, "u_bot", "prxbot", 1_700_000_000_000_i64, "c_1")
                .is_none()
        );

        let mentioned = json!({
            "id": "p_201",
            "user_id": "u_1",
            "message": "  @PRXBot  summarize incidents  ",
            "create_at": 1_700_000_500_000_i64,
            "root_id": ""
        });
        let accepted = mention_only
            .evaluate_post(&mentioned, "u_bot", "prxbot", 1_700_000_000_000_i64, "c_1")
            .expect("test: @-mentioned post must be accepted");
        assert_eq!(accepted.content, "summarize incidents");
    }
}
