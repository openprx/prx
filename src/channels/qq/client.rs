//! QQ Official Bot REST v2 client, OAuth2 token cache, and `Channel` implementation.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail, ensure};
use async_trait::async_trait;
use serde_json::json;
use tokio::sync::{Mutex, RwLock, mpsc};

use crate::channels::activity::LivenessModel;
use crate::channels::traits::{Channel, ChannelMessage, SendMessage};

const QQ_REST_API_ROOT: &str = "https://api.sgroup.qq.com";
const QQ_OAUTH_TOKEN_ENDPOINT: &str = "https://bots.qq.com/app/getAppAccessToken";
const DEFAULT_TOKEN_TTL_SECS: u64 = 7_200;
const TOKEN_REFRESH_MARGIN_SECS: u64 = 60;
const SEEN_IDS_LIMIT: usize = 10_000;

/// Maximum expected silence across QQ Gateway frames (server heartbeat ~41.25s + ACKs).
///
/// Reporting budget for liveness diagnostics only; never enforced as a socket timeout.
pub(super) const QQ_LIVENESS_SILENCE_SECS: u64 = 180;

#[derive(Debug, Clone)]
struct CachedAccessToken {
    secret: String,
    refresh_at_epoch: u64,
}

#[derive(Debug, Default)]
struct FifoMessageIdSet {
    insertion_order: VecDeque<String>,
    present: HashSet<String>,
}

impl FifoMessageIdSet {
    fn check_or_record(&mut self, message_id: &str) -> bool {
        if message_id.is_empty() {
            return false;
        }
        if self.present.contains(message_id) {
            return true;
        }
        if self.present.len() >= SEEN_IDS_LIMIT {
            let evict_count = SEEN_IDS_LIMIT / 2;
            for _ in 0..evict_count {
                if let Some(oldest) = self.insertion_order.pop_front() {
                    self.present.remove(&oldest);
                }
            }
        }
        let owned = message_id.to_owned();
        self.present.insert(owned.clone());
        self.insertion_order.push_back(owned);
        false
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn parse_expires_in_secs(field: Option<&serde_json::Value>) -> u64 {
    match field {
        Some(serde_json::Value::Number(num)) => num.as_u64(),
        Some(serde_json::Value::String(text)) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
    .unwrap_or(DEFAULT_TOKEN_TTL_SECS)
}

fn build_outbound_endpoint(recipient: &str) -> String {
    recipient.strip_prefix("group:").map_or_else(
        || {
            let user_openid = recipient.strip_prefix("user:").unwrap_or(recipient);
            format!("{QQ_REST_API_ROOT}/v2/users/{user_openid}/messages")
        },
        |group_openid| format!("{QQ_REST_API_ROOT}/v2/groups/{group_openid}/messages"),
    )
}

fn require_https_endpoint(url: &str) -> Result<()> {
    ensure!(
        url.starts_with("https://"),
        "refusing QQ API transmission over non-HTTPS endpoint"
    );
    Ok(())
}

/// Tencent QQ Official Bot channel adapter using OAuth2 app credentials and Gateway WebSocket events.
pub struct QQChannel {
    app_id: String,
    app_secret: String,
    permitted_users: Vec<String>,
    cached_token: Arc<RwLock<Option<CachedAccessToken>>>,
    seen_messages: Arc<Mutex<FifoMessageIdSet>>,
}

impl QQChannel {
    /// Construct a QQ Bot channel adapter with application credentials and allowed user `openid`s.
    #[must_use]
    pub fn new(app_id: String, app_secret: String, allowed_users: Vec<String>) -> Self {
        Self {
            app_id,
            app_secret,
            permitted_users: allowed_users,
            cached_token: Arc::new(RwLock::new(None)),
            seen_messages: Arc::new(Mutex::new(FifoMessageIdSet::default())),
        }
    }

    fn runtime_http_client() -> reqwest::Client {
        crate::config::build_runtime_proxy_client("channel.qq").unwrap_or_else(|err| {
            tracing::error!("proxy client setup failed for channel.qq, falling back to direct client: {err}");
            reqwest::Client::new()
        })
    }

    pub(super) fn allows_user(&self, openid: &str) -> bool {
        self.permitted_users.iter().any(|entry| entry == "*" || entry == openid)
    }

    pub(super) async fn seen_or_insert_message(&self, msg_id: &str) -> bool {
        let mut guard = self.seen_messages.lock().await;
        guard.check_or_record(msg_id)
    }

    async fn exchange_app_credentials(&self) -> Result<CachedAccessToken> {
        let payload = json!({
            "appId": self.app_id,
            "clientSecret": self.app_secret,
        });

        let response = Self::runtime_http_client()
            .post(QQ_OAUTH_TOKEN_ENDPOINT)
            .json(&payload)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            bail!("QQ OAuth2 token exchange failed ({status}): {detail}");
        }

        let body: serde_json::Value = response.json().await?;
        let token_str = body
            .get("access_token")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("QQ OAuth2 response did not include access_token"))?
            .to_owned();

        let ttl_secs = parse_expires_in_secs(body.get("expires_in"));
        let refresh_at_epoch = unix_now_secs().saturating_add(ttl_secs.saturating_sub(TOKEN_REFRESH_MARGIN_SECS));

        Ok(CachedAccessToken {
            secret: token_str,
            refresh_at_epoch,
        })
    }

    pub(super) async fn active_access_token(&self) -> Result<String> {
        let now = unix_now_secs();
        {
            let reader = self.cached_token.read().await;
            if let Some(ref entry) = *reader {
                if now < entry.refresh_at_epoch {
                    return Ok(entry.secret.clone());
                }
            }
        }

        let fresh = self.exchange_app_credentials().await?;
        let secret = fresh.secret.clone();
        *self.cached_token.write().await = Some(fresh);
        Ok(secret)
    }

    pub(super) async fn discover_gateway_url(&self, token: &str) -> Result<String> {
        let endpoint = format!("{QQ_REST_API_ROOT}/gateway");
        let response = Self::runtime_http_client()
            .get(&endpoint)
            .header("Authorization", format!("QQBot {token}"))
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            bail!("QQ gateway discovery failed ({status}): {detail}");
        }

        let body: serde_json::Value = response.json().await?;
        body.get("url")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("QQ gateway discovery payload missing url field"))
    }
}

#[async_trait]
impl Channel for QQChannel {
    fn name(&self) -> &str {
        "qq"
    }

    fn liveness_expectation(&self) -> LivenessModel {
        LivenessModel::Bounded(Duration::from_secs(QQ_LIVENESS_SILENCE_SECS))
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        let token = self.active_access_token().await?;
        let endpoint = build_outbound_endpoint(&message.recipient);
        require_https_endpoint(&endpoint)?;

        let payload = json!({
            "content": message.content,
            "msg_type": 0,
        });

        let response = Self::runtime_http_client()
            .post(&endpoint)
            .header("Authorization", format!("QQBot {token}"))
            .json(&payload)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            bail!("QQ message delivery failed ({status}): {detail}");
        }

        Ok(())
    }

    async fn listen(&self, tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        self.drive_gateway_loop(tx).await
    }

    async fn health_check(&self) -> bool {
        self.exchange_app_credentials().await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_name_and_user_allowlist_rules() {
        let deny_all = QQChannel::new("app-1".to_owned(), "sec-1".to_owned(), Vec::new());
        assert_eq!(deny_all.name(), "qq", "channel name must be qq");
        assert!(
            !deny_all.allows_user("openid_1"),
            "empty allowlist must deny every user"
        );

        let specific = QQChannel::new(
            "app-1".to_owned(),
            "sec-1".to_owned(),
            vec!["openid_allowed".to_owned()],
        );
        assert!(specific.allows_user("openid_allowed"));
        assert!(!specific.allows_user("openid_other"));

        let wildcard = QQChannel::new("app-1".to_owned(), "sec-1".to_owned(), vec!["*".to_owned()]);
        assert!(wildcard.allows_user("any_openid"));
    }

    #[test]
    fn outbound_endpoint_routes_groups_and_direct_users_over_https() {
        assert_eq!(
            build_outbound_endpoint("group:grp_88"),
            "https://api.sgroup.qq.com/v2/groups/grp_88/messages"
        );
        assert_eq!(
            build_outbound_endpoint("user:usr_42"),
            "https://api.sgroup.qq.com/v2/users/usr_42/messages"
        );
        assert_eq!(
            build_outbound_endpoint("usr_bare"),
            "https://api.sgroup.qq.com/v2/users/usr_bare/messages"
        );
        assert!(require_https_endpoint("https://api.sgroup.qq.com/v2").is_ok());
        assert!(require_https_endpoint("http://api.sgroup.qq.com/v2").is_err());
    }

    #[tokio::test]
    async fn deduplicator_tracks_non_empty_ids_and_ignores_blank_ids() {
        let adapter = QQChannel::new("app-1".to_owned(), "sec-1".to_owned(), Vec::new());
        assert!(!adapter.seen_or_insert_message("evt_101").await);
        assert!(adapter.seen_or_insert_message("evt_101").await);
        assert!(!adapter.seen_or_insert_message("evt_102").await);

        assert!(!adapter.seen_or_insert_message("").await);
        assert!(
            !adapter.seen_or_insert_message("").await,
            "blank IDs must never collide as duplicates"
        );
    }

    #[test]
    fn qq_schema_deserializes_expected_fields() {
        let raw_toml = r#"
app_id = "102030"
app_secret = "fixture_secret"
allowed_users = ["openid_alpha"]
"#;
        let parsed: crate::config::schema::QQConfig = toml::from_str(raw_toml).expect("test: valid QQConfig TOML");
        assert_eq!(parsed.app_id, "102030");
        assert_eq!(parsed.app_secret, "fixture_secret");
        assert_eq!(parsed.allowed_users, vec!["openid_alpha"]);
    }
}
