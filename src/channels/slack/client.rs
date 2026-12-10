//! Slack Web API polling listener and message sender.

use super::cursor::{read_watermark, write_watermark};
use crate::channels::activity::{LivenessModel, record_upstream};
use crate::channels::traits::{Channel, ChannelMessage, ChatKind, SendMessage};
use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

const SLACK_API_ORIGIN: &str = "https://slack.com/api";
const HISTORY_POLL_SECS: u64 = 3;
const ERROR_BACKOFF_CAP_SECS: u64 = 60;
const LIVENESS_MARGIN_SECS: u64 = 15;
const HISTORY_FETCH_LIMIT: &str = "10";

#[derive(Debug, Deserialize)]
struct AuthTestPayload {
    #[serde(default = "default_ok_true")]
    ok: bool,
    user_id: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct ChatPostRequest<'a> {
    channel: &'a str,
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_ts: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
struct SlackStatusEnvelope {
    #[serde(default = "default_ok_true")]
    ok: bool,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HistoryEnvelope {
    #[serde(default = "default_ok_true")]
    ok: bool,
    error: Option<String>,
    #[serde(default)]
    messages: Vec<HistoryEntry>,
}

#[derive(Debug, Deserialize)]
struct HistoryEntry {
    ts: Option<String>,
    thread_ts: Option<String>,
    user: Option<String>,
    text: Option<String>,
    #[serde(default)]
    files: Vec<SharedFileMeta>,
}

#[derive(Debug, Deserialize)]
struct SharedFileMeta {
    name: Option<String>,
    title: Option<String>,
}

const fn default_ok_true() -> bool {
    true
}

/// Slack channel adapter backed by Web API `conversations.history` and `chat.postMessage`.
pub struct SlackChannel {
    token: String,
    target_channel: Option<String>,
    permitted_users: Vec<String>,
    state_root: Option<PathBuf>,
    api_origin: Option<String>,
}

impl SlackChannel {
    /// Construct a Slack adapter with the bot OAuth token, optional target channel ID,
    /// and allowed Slack user IDs (`"*"` permits any workspace user; empty denies all).
    #[must_use]
    pub const fn new(bot_token: String, channel_id: Option<String>, allowed_users: Vec<String>) -> Self {
        Self {
            token: bot_token,
            target_channel: channel_id,
            permitted_users: allowed_users,
            state_root: None,
            api_origin: None,
        }
    }

    /// Configure the workspace directory used to persist per-channel history watermarks.
    #[must_use]
    pub fn with_workspace_dir(mut self, workspace_dir: PathBuf) -> Self {
        self.state_root = Some(workspace_dir);
        self
    }

    #[cfg(test)]
    fn with_api_origin(mut self, origin: impl Into<String>) -> Self {
        self.api_origin = Some(origin.into());
        self
    }

    fn endpoint(&self, method: &str) -> String {
        let base = self.api_origin.as_deref().unwrap_or(SLACK_API_ORIGIN);
        format!("{}/{method}", base.trim_end_matches('/'))
    }

    fn build_http_client() -> reqwest::Client {
        match crate::config::build_runtime_proxy_client("channel.slack") {
            Ok(client) => client,
            Err(err) => {
                tracing::error!(error = %err, "failed to build proxy client for channel.slack; falling back to direct client");
                reqwest::Client::new()
            }
        }
    }

    fn sender_is_permitted(&self, slack_user_id: &str) -> bool {
        self.permitted_users
            .iter()
            .any(|rule| rule == "*" || rule == slack_user_id)
    }

    fn effective_thread_anchor(entry: &HistoryEntry, message_ts: &str) -> Option<String> {
        if let Some(root_ts) = entry.thread_ts.as_deref().filter(|s| !s.is_empty()) {
            return Some(root_ts.to_string());
        }
        if message_ts.is_empty() {
            None
        } else {
            Some(message_ts.to_string())
        }
    }

    fn render_entry_body(entry: &HistoryEntry) -> String {
        let base_text = entry.text.as_deref().unwrap_or("");
        if entry.files.is_empty() {
            return base_text.to_string();
        }

        let mut out = base_text.to_string();
        for file in &entry.files {
            let label = file
                .name
                .as_deref()
                .or(file.title.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("attachment");
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("[Slack File: ");
            out.push_str(label);
            out.push(']');
        }
        out
    }

    fn backoff_for_failures(failure_streak: u32) -> Duration {
        let power = failure_streak.clamp(1, 6);
        let delay_secs = 2_u64.saturating_pow(power).min(ERROR_BACKOFF_CAP_SECS);
        Duration::from_secs(delay_secs)
    }

    fn deterministic_message_id(channel_id: &str, ts: &str) -> String {
        format!("slack_{channel_id}_{ts}")
    }

    async fn resolve_self_user_id(&self, client: &reqwest::Client) -> Result<String> {
        let response = client
            .get(self.endpoint("auth.test"))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        let payload: AuthTestPayload = response.json().await.map_err(reqwest::Error::without_url)?;
        if !payload.ok {
            let code = payload.error.as_deref().unwrap_or("unknown");
            bail!("Slack auth.test rejected request: {code}");
        }

        payload
            .user_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow!("Slack auth.test response omitted user_id"))
    }

    async fn advance_watermark(&self, channel_id: &str, current: &mut String, candidate: &str) -> Result<()> {
        if !candidate.is_empty() && candidate > current.as_str() {
            candidate.clone_into(current);
            write_watermark(self.state_root.as_deref(), channel_id, current).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl Channel for SlackChannel {
    fn name(&self) -> &str {
        "slack"
    }

    fn liveness_expectation(&self) -> LivenessModel {
        LivenessModel::Bounded(Duration::from_secs(
            HISTORY_POLL_SECS + ERROR_BACKOFF_CAP_SECS + LIVENESS_MARGIN_SECS,
        ))
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        let client = Self::build_http_client();
        let request_body = ChatPostRequest {
            channel: &message.recipient,
            text: &message.content,
            thread_ts: message.thread_ts.as_deref(),
        };

        let response = client
            .post(self.endpoint("chat.postMessage"))
            .bearer_auth(&self.token)
            .json(&request_body)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        let http_status = response.status();
        let raw_body = response
            .text()
            .await
            .map_err(reqwest::Error::without_url)
            .unwrap_or_else(|err| format!("<unreadable response: {err}>"));

        if !http_status.is_success() {
            bail!("Slack chat.postMessage HTTP failure ({http_status}): {raw_body}");
        }

        if let Ok(envelope) = serde_json::from_str::<SlackStatusEnvelope>(&raw_body) {
            if !envelope.ok {
                let reason = envelope.error.as_deref().unwrap_or("unknown");
                bail!("Slack chat.postMessage error: {reason}");
            }
        }

        Ok(())
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        let channel_id = self
            .target_channel
            .clone()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| anyhow!("Slack channel_id must be configured to run listener"))?;

        let client = Self::build_http_client();
        let self_user_id = self
            .resolve_self_user_id(&client)
            .await
            .map_err(|err| anyhow!("failed to resolve Slack bot identity: {err}"))?;

        let mut watermark = read_watermark(self.state_root.as_deref(), &channel_id).await?;
        let mut failure_streak = 0_u32;

        tracing::info!(channel_id = %channel_id, "Slack history poller active");

        loop {
            tokio::time::sleep(Duration::from_secs(HISTORY_POLL_SECS)).await;

            let mut query_pairs = vec![("channel", channel_id.as_str()), ("limit", HISTORY_FETCH_LIMIT)];
            let watermark_snapshot = watermark.clone();
            if !watermark_snapshot.is_empty() {
                query_pairs.push(("oldest", watermark_snapshot.as_str()));
            }

            let http_resp = match client
                .get(self.endpoint("conversations.history"))
                .bearer_auth(&self.token)
                .query(&query_pairs)
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(err) => {
                    let clean_err = err.without_url();
                    tracing::warn!(error = %clean_err, "Slack conversations.history transport failure");
                    failure_streak = failure_streak.saturating_add(1);
                    tokio::time::sleep(Self::backoff_for_failures(failure_streak)).await;
                    continue;
                }
            };

            let envelope: HistoryEnvelope = match http_resp.json().await {
                Ok(parsed) => parsed,
                Err(err) => {
                    let clean_err = err.without_url();
                    tracing::warn!(error = %clean_err, "Slack conversations.history JSON decode failure");
                    failure_streak = failure_streak.saturating_add(1);
                    tokio::time::sleep(Self::backoff_for_failures(failure_streak)).await;
                    continue;
                }
            };

            if !envelope.ok {
                let reason = envelope.error.as_deref().unwrap_or("unknown");
                tracing::warn!(reason = %reason, "Slack conversations.history returned API error");
                failure_streak = failure_streak.saturating_add(1);
                tokio::time::sleep(Self::backoff_for_failures(failure_streak)).await;
                continue;
            }

            failure_streak = 0;
            record_upstream(self.name());

            for entry in envelope.messages.iter().rev() {
                let entry_ts = entry.ts.as_deref().unwrap_or("");
                let sender_id = entry.user.as_deref().unwrap_or("unknown");

                if sender_id == self_user_id {
                    self.advance_watermark(&channel_id, &mut watermark, entry_ts).await?;
                    continue;
                }

                if !self.sender_is_permitted(sender_id) {
                    tracing::warn!(sender_id = %sender_id, "Slack: dropping message from non-allowlisted user");
                    self.advance_watermark(&channel_id, &mut watermark, entry_ts).await?;
                    continue;
                }

                if entry_ts.is_empty() || entry_ts <= watermark.as_str() {
                    continue;
                }

                let body = Self::render_entry_body(entry);
                if body.is_empty() {
                    self.advance_watermark(&channel_id, &mut watermark, entry_ts).await?;
                    continue;
                }

                let now_epoch = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();

                let inbound = ChannelMessage {
                    id: Self::deterministic_message_id(&channel_id, entry_ts),
                    sender: sender_id.to_string(),
                    reply_target: channel_id.clone(),
                    content: body,
                    channel: "slack".to_string(),
                    timestamp: now_epoch,
                    chat_kind: ChatKind::Dm,
                    chat_title: None,
                    sender_display: None,
                    thread_ts: Self::effective_thread_anchor(entry, entry_ts),
                    mentioned_uuids: Vec::new(),
                    mentioned: false,
                    is_group_hint: false,
                    sender_is_bot: false,
                };

                if tx.send(inbound).await.is_err() {
                    return Ok(());
                }

                self.advance_watermark(&channel_id, &mut watermark, entry_ts).await?;
            }
        }
    }

    async fn health_check(&self) -> bool {
        Self::build_http_client()
            .get(self.endpoint("auth.test"))
            .bearer_auth(&self.token)
            .send()
            .await
            .is_ok_and(|resp| resp.status().is_success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn channel_identifier_is_slack() {
        let adapter = SlackChannel::new("xoxb-placeholder".into(), Some("C42".into()), Vec::new());
        assert_eq!(adapter.name(), "slack", "channel name contract must be 'slack'");
        assert_eq!(
            adapter.target_channel.as_deref(),
            Some("C42"),
            "configured channel id must be retained"
        );
    }

    #[test]
    fn allowlist_enforces_deny_by_default_exact_match_and_wildcard() {
        let closed = SlackChannel::new("xoxb-placeholder".into(), None, Vec::new());
        assert!(
            !closed.sender_is_permitted("U100"),
            "empty allowlist must deny every Slack user"
        );

        let open = SlackChannel::new("xoxb-placeholder".into(), None, vec!["*".into()]);
        assert!(open.sender_is_permitted("U100"), "wildcard must admit any user");

        let scoped = SlackChannel::new("xoxb-placeholder".into(), None, vec!["U100".into(), "U200".into()]);
        assert!(scoped.sender_is_permitted("U100"), "explicitly listed user is admitted");
        assert!(scoped.sender_is_permitted("U200"), "second listed user is admitted");
        assert!(!scoped.sender_is_permitted("U300"), "unlisted user is rejected");
        assert!(
            !scoped.sender_is_permitted("u100"),
            "Slack user ID matching is case-sensitive"
        );
        assert!(
            !scoped.sender_is_permitted("U1000"),
            "substring prefix must not match longer user ID"
        );
        assert!(!scoped.sender_is_permitted(""), "empty sender ID must be rejected");
    }

    #[test]
    fn thread_anchor_prefers_root_thread_ts_and_degrades_to_message_ts() {
        let threaded = HistoryEntry {
            ts: Some("1700.002".into()),
            thread_ts: Some("1700.001".into()),
            user: Some("U1".into()),
            text: Some("reply".into()),
            files: Vec::new(),
        };
        assert_eq!(
            SlackChannel::effective_thread_anchor(&threaded, "1700.002").as_deref(),
            Some("1700.001"),
            "thread reply must preserve root thread_ts"
        );

        let top_level = HistoryEntry {
            ts: Some("1700.001".into()),
            thread_ts: None,
            user: Some("U1".into()),
            text: Some("hello".into()),
            files: Vec::new(),
        };
        assert_eq!(
            SlackChannel::effective_thread_anchor(&top_level, "1700.001").as_deref(),
            Some("1700.001"),
            "top-level message should anchor replies to its own ts"
        );

        let missing = HistoryEntry {
            ts: None,
            thread_ts: None,
            user: None,
            text: None,
            files: Vec::new(),
        };
        assert_eq!(
            SlackChannel::effective_thread_anchor(&missing, ""),
            None,
            "missing timestamp must yield None"
        );
    }

    #[test]
    fn render_entry_body_includes_file_metadata_when_present() {
        let file_only = HistoryEntry {
            ts: Some("1700.010".into()),
            thread_ts: None,
            user: Some("U1".into()),
            text: Some(String::new()),
            files: vec![SharedFileMeta {
                name: Some("report.pdf".into()),
                title: None,
            }],
        };
        assert_eq!(
            SlackChannel::render_entry_body(&file_only),
            "[Slack File: report.pdf]",
            "shared file without text should still render an attachment tag"
        );
    }

    #[test]
    fn deterministic_message_id_has_expected_prefix_and_components() {
        let first = SlackChannel::deterministic_message_id("C123", "1700000000.000100");
        let second = SlackChannel::deterministic_message_id("C123", "1700000000.000100");
        let other_chan = SlackChannel::deterministic_message_id("C999", "1700000000.000100");
        assert_eq!(first, "slack_C123_1700000000.000100");
        assert_eq!(first, second);
        assert_ne!(first, other_chan);
    }

    #[test]
    fn backoff_ladder_doubles_and_caps_at_sixty_seconds() {
        assert_eq!(SlackChannel::backoff_for_failures(1), Duration::from_secs(2));
        assert_eq!(SlackChannel::backoff_for_failures(2), Duration::from_secs(4));
        assert_eq!(SlackChannel::backoff_for_failures(5), Duration::from_secs(32));
        assert_eq!(SlackChannel::backoff_for_failures(7), Duration::from_secs(60));
        assert_eq!(SlackChannel::backoff_for_failures(50), Duration::from_secs(60));
    }

    #[tokio::test]
    async fn send_posts_json_and_propagates_slack_api_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("test: bind mock server");
        let addr = listener.local_addr().expect("test: local addr");

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("test: accept 1");
            let mut buf = [0_u8; 2048];
            let read_len = (&mut stream).take(2048).read(&mut buf).await.expect("test: read req 1");
            let req_text = String::from_utf8_lossy(buf.get(..read_len).unwrap_or_default()).into_owned();
            let ok_reply = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
            stream.write_all(ok_reply).await.expect("test: write resp 1");

            let (mut stream2, _) = listener.accept().await.expect("test: accept 2");
            let mut buf2 = [0_u8; 2048];
            let _ = (&mut stream2)
                .take(2048)
                .read(&mut buf2)
                .await
                .expect("test: read req 2");
            let err_body = r#"{"ok":false,"error":"channel_not_found"}"#;
            let err_reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err_body}",
                err_body.len()
            );
            stream2
                .write_all(err_reply.as_bytes())
                .await
                .expect("test: write resp 2");
            req_text
        });

        let adapter = SlackChannel::new("xoxb-test-token".into(), None, vec!["*".into()])
            .with_api_origin(format!("http://{addr}"));

        let outbound = SendMessage::new("status green", "C777").in_thread(Some("1700.001".into()));
        tokio::time::timeout(Duration::from_secs(5), adapter.send(&outbound))
            .await
            .expect("test: send timeout")
            .expect("test: ok response succeeds");

        let err = tokio::time::timeout(Duration::from_secs(5), adapter.send(&outbound))
            .await
            .expect("test: error send timeout")
            .expect_err("test: ok=false must return Err");
        assert!(
            err.to_string().contains("channel_not_found"),
            "Slack application error code should appear in returned error: {err}"
        );

        let captured_req = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("test: server join timeout")
            .expect("test: server task panic");
        assert!(
            captured_req.contains("\"thread_ts\":\"1700.001\""),
            "thread_ts must be serialized when present: {captured_req}"
        );
    }
}
