//! `DingTalk` `OpenAPI` client, session-webhook routing, and [`Channel`] implementation.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::Deserialize;
use tokio::sync::{RwLock, mpsc};

use crate::channels::activity::LivenessModel;
use crate::channels::traits::{Channel, ChannelMessage, SendMessage};

/// Subscription topic for `DingTalk` robot message callbacks over Stream Mode.
const BOT_STREAM_TOPIC: &str = "/v1.0/im/bot/messages/get";

/// Default `DingTalk` `OpenAPI` origin.
const DEFAULT_API_ORIGIN: &str = "https://api.dingtalk.com";

/// Maximum expected inter-frame quiet period (seconds) reported to the liveness monitor.
const STREAM_LIVENESS_WINDOW_SECS: u64 = 180;

/// Deduplication retention window for delivered `DingTalk` callback `msgId` values.
pub(super) const CALLBACK_DEDUP_WINDOW: Duration = Duration::from_mins(30);

/// Clock-skew buffer (milliseconds) subtracted from `sessionWebhookExpiredTime`.
pub(super) const SESSION_WEBHOOK_SKEW_MS: u64 = 2_000;

/// Early-refresh buffer subtracted from `OpenAPI` `accessToken` lifetimes.
const OAUTH_REFRESH_MARGIN: Duration = Duration::from_mins(2);

/// Destination target for proactive `OpenAPI` robot delivery when a session webhook expires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum FallbackRecipient {
    /// Direct 1:1 message addressed by staff identifier.
    DirectStaff { staff_id: String },
    /// Group conversation addressed by `openConversationId`.
    GroupConversation { open_conversation_id: String },
}

/// Stored reply routing state captured from an inbound `DingTalk` callback frame.
#[derive(Clone, Debug)]
pub(super) struct ReplyDestination {
    pub(super) webhook_url: String,
    pub(super) expires_unix_ms: Option<u64>,
    pub(super) robot_code: String,
    pub(super) fallback: FallbackRecipient,
}

impl ReplyDestination {
    /// Returns `true` when the temporary session webhook has not yet reached its expiry margin.
    pub(super) fn has_active_webhook(&self, current_unix_ms: u64) -> bool {
        self.expires_unix_ms
            .is_none_or(|deadline| current_unix_ms.saturating_add(SESSION_WEBHOOK_SKEW_MS) < deadline)
    }
}

/// Cached `OpenAPI` bearer token with monotonic expiration instant.
#[derive(Clone, Debug)]
struct CachedOAuthToken {
    token: String,
    valid_until: Instant,
}

/// Response payload returned by `/v1.0/gateway/connections/open`.
#[derive(Debug, Deserialize)]
pub(super) struct StreamTicketReply {
    pub(super) endpoint: String,
    pub(super) ticket: String,
}

/// Response payload returned by `/v1.0/oauth2/accessToken`.
#[derive(Debug, Deserialize)]
struct OAuthTokenReply {
    #[serde(rename = "accessToken")]
    access_token: String,
    #[serde(rename = "expireIn")]
    expire_in: Option<u64>,
}

/// `DingTalk` messaging channel backed by Stream Mode `WebSocket` events.
///
/// Outbound replies use the per-conversation `sessionWebhook` while valid and
/// transparently switch to proactive `OpenAPI` robot endpoints once expired or rejected.
pub struct DingTalkChannel {
    pub(super) client_id: String,
    client_secret: String,
    allowed_users: Vec<String>,
    pub(super) reply_routes: Arc<RwLock<HashMap<String, ReplyDestination>>>,
    pub(super) delivered_ids: Arc<RwLock<HashMap<String, Instant>>>,
    cached_oauth: Arc<RwLock<Option<CachedOAuthToken>>>,
    pub(super) api_origin: String,
}

impl fmt::Debug for DingTalkChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DingTalkChannel")
            .field("client_id", &self.client_id)
            .field("client_secret", &"[REDACTED]")
            .field("allowed_users", &self.allowed_users)
            .field("api_origin", &self.api_origin)
            .finish_non_exhaustive()
    }
}

impl DingTalkChannel {
    /// Creates a new `DingTalkChannel` with application credentials and staff allowlist.
    #[must_use]
    pub fn new(client_id: String, client_secret: String, allowed_users: Vec<String>) -> Self {
        Self {
            client_id,
            client_secret,
            allowed_users,
            reply_routes: Arc::new(RwLock::new(HashMap::new())),
            delivered_ids: Arc::new(RwLock::new(HashMap::new())),
            cached_oauth: Arc::new(RwLock::new(None)),
            api_origin: DEFAULT_API_ORIGIN.to_string(),
        }
    }

    pub(super) fn build_http_client(&self) -> reqwest::Client {
        match crate::config::build_runtime_proxy_client("channel.dingtalk") {
            Ok(client) => client,
            Err(err) => {
                tracing::error!("channel.dingtalk proxy client failed, falling back to direct client: {err}");
                reqwest::Client::new()
            }
        }
    }

    /// Checks whether `staff_id` is authorized by `allowed_users` (`"*"` permits all senders).
    pub(super) fn allows_sender(&self, staff_id: &str) -> bool {
        self.allowed_users
            .iter()
            .any(|allowed| allowed == "*" || allowed == staff_id)
    }

    /// Requests a fresh Stream Mode `WebSocket` endpoint and one-time connection ticket.
    pub(super) async fn open_stream_ticket(&self) -> anyhow::Result<StreamTicketReply> {
        let payload = serde_json::json!({
            "clientId": self.client_id,
            "clientSecret": self.client_secret,
            "subscriptions": [
                {
                    "type": "CALLBACK",
                    "topic": BOT_STREAM_TOPIC,
                }
            ],
        });
        let url = format!("{}/v1.0/gateway/connections/open", self.api_origin);
        let response = self
            .build_http_client()
            .post(url)
            .json(&payload)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            anyhow::bail!("DingTalk stream ticket exchange failed ({status}): {detail}");
        }

        response
            .json::<StreamTicketReply>()
            .await
            .map_err(|err| anyhow::anyhow!("DingTalk stream ticket decode error: {}", err.without_url()))
    }

    /// Fetches or reuses a cached `OpenAPI` access token for proactive robot delivery.
    async fn fetch_oauth_token(&self) -> anyhow::Result<String> {
        if let Some(existing) = self.cached_oauth.read().await.as_ref()
            && Instant::now() < existing.valid_until
        {
            return Ok(existing.token.clone());
        }

        let request_body = serde_json::json!({
            "appKey": self.client_id,
            "appSecret": self.client_secret,
        });
        let token_endpoint = format!("{}/v1.0/oauth2/accessToken", self.api_origin);
        let response = self
            .build_http_client()
            .post(token_endpoint)
            .json(&request_body)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            anyhow::bail!("DingTalk OAuth token exchange failed ({status}): {detail}");
        }

        let parsed = response
            .json::<OAuthTokenReply>()
            .await
            .map_err(|err| anyhow::anyhow!("DingTalk OAuth token decode failed: {}", err.without_url()))?;
        if parsed.access_token.is_empty() {
            anyhow::bail!("DingTalk OAuth response returned an empty accessToken");
        }

        let ttl = Duration::from_secs(parsed.expire_in.unwrap_or(7_200));
        let valid_until = Instant::now() + ttl.saturating_sub(OAUTH_REFRESH_MARGIN);
        let fresh_token = parsed.access_token;
        *self.cached_oauth.write().await = Some(CachedOAuthToken {
            token: fresh_token.clone(),
            valid_until,
        });
        Ok(fresh_token)
    }

    /// Posts a markdown reply directly to the temporary `sessionWebhook` URL.
    async fn try_deliver_via_webhook(
        &self,
        route: &ReplyDestination,
        recipient: &str,
        title: &str,
        content: &str,
    ) -> bool {
        let payload = serde_json::json!({
            "msgtype": "markdown",
            "markdown": {
                "title": title,
                "text": content,
            },
        });

        let outcome = self
            .build_http_client()
            .post(&route.webhook_url)
            .json(&payload)
            .send()
            .await
            .map_err(webhook_failure_text);

        match outcome {
            Ok(response) => {
                let status = response.status();
                let body_text = response.text().await.unwrap_or_default();
                let business_err = extract_nonzero_errcode(&body_text);
                if status.is_success() && business_err.is_none() {
                    return true;
                }
                tracing::warn!(
                    recipient = %recipient,
                    status = %status,
                    "DingTalk sessionWebhook refused reply ({body_text}); switching to proactive OpenAPI"
                );
            }
            Err(redacted_err) => {
                tracing::warn!(
                    recipient = %recipient,
                    "DingTalk sessionWebhook transport failed ({redacted_err}); switching to proactive OpenAPI"
                );
            }
        }
        false
    }

    /// Delivers a markdown message via `DingTalk` proactive robot endpoints.
    async fn deliver_proactive_markdown(
        &self,
        route: &ReplyDestination,
        title: &str,
        markdown_body: &str,
    ) -> anyhow::Result<()> {
        let token = self.fetch_oauth_token().await?;
        let msg_param = serde_json::to_string(&serde_json::json!({
            "title": title,
            "text": markdown_body,
        }))?;

        let (endpoint, payload) = match &route.fallback {
            FallbackRecipient::DirectStaff { staff_id } => (
                format!("{}/v1.0/robot/oToMessages/batchSend", self.api_origin),
                serde_json::json!({
                    "robotCode": route.robot_code,
                    "userIds": [staff_id],
                    "msgKey": "sampleMarkdown",
                    "msgParam": msg_param,
                }),
            ),
            FallbackRecipient::GroupConversation { open_conversation_id } => (
                format!("{}/v1.0/robot/groupMessages/send", self.api_origin),
                serde_json::json!({
                    "robotCode": route.robot_code,
                    "openConversationId": open_conversation_id,
                    "msgKey": "sampleMarkdown",
                    "msgParam": msg_param,
                }),
            ),
        };

        let response = self
            .build_http_client()
            .post(endpoint)
            .header("x-acs-dingtalk-access-token", token)
            .json(&payload)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;

        let status = response.status();
        let raw_body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            anyhow::bail!("DingTalk proactive API HTTP failure ({status}): {raw_body}");
        }
        if let Some(code) = extract_nonzero_errcode(&raw_body) {
            anyhow::bail!("DingTalk proactive API rejected payload (errcode={code}): {raw_body}");
        }
        Ok(())
    }
}

#[async_trait]
impl Channel for DingTalkChannel {
    fn name(&self) -> &str {
        "dingtalk"
    }

    fn liveness_expectation(&self) -> LivenessModel {
        LivenessModel::Bounded(Duration::from_secs(STREAM_LIVENESS_WINDOW_SECS))
    }

    async fn send(&self, message: &SendMessage) -> anyhow::Result<()> {
        let route = self.reply_routes.read().await.get(&message.recipient).cloned();
        let Some(route) = route else {
            anyhow::bail!(
                "DingTalk has no active session route for recipient '{}'; an inbound message must arrive first",
                message.recipient
            );
        };

        let markdown_title = message.subject.as_deref().unwrap_or("OpenPRX");
        if route.has_active_webhook(current_epoch_millis()) {
            if self
                .try_deliver_via_webhook(&route, &message.recipient, markdown_title, &message.content)
                .await
            {
                return Ok(());
            }
        } else {
            tracing::info!(
                recipient = %message.recipient,
                "DingTalk sessionWebhook has expired; using proactive OpenAPI fallback"
            );
        }

        self.deliver_proactive_markdown(&route, markdown_title, &message.content)
            .await
            .map_err(|err| {
                let sanitized = crate::security::redaction::redact_provider_text(&format!("{err:#}"));
                tracing::error!(
                    recipient = %message.recipient,
                    error = %sanitized,
                    "DingTalk reply delivery failed across both sessionWebhook and proactive OpenAPI"
                );
                err.context(format!(
                    "DingTalk reply to {} could not be delivered via sessionWebhook or proactive OpenAPI",
                    message.recipient
                ))
            })
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        tracing::info!("DingTalk: requesting Stream Mode gateway ticket");
        let ticket_reply = self.open_stream_ticket().await?;
        let socket = super::listen(&ticket_reply).await?;
        self.drive_stream_socket(socket, tx).await
    }

    async fn health_check(&self) -> bool {
        self.open_stream_ticket().await.is_ok()
    }
}

/// Strips the URL (and embedded session capabilities) from a `reqwest::Error`.
pub(super) fn webhook_failure_text(error: reqwest::Error) -> String {
    format!("session webhook: {}", error.without_url())
}

/// Inspects a `DingTalk` JSON response body for a non-zero legacy `errcode`.
pub(super) fn extract_nonzero_errcode(raw_body: &str) -> Option<i64> {
    let parsed = serde_json::from_str::<serde_json::Value>(raw_body).ok()?;
    parsed.get("errcode")?.as_i64().filter(|code| *code != 0)
}

/// Current wall-clock timestamp in Unix milliseconds.
pub(super) fn current_epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
