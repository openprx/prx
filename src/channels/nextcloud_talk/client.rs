//! Nextcloud Talk OCS chat client and `Channel` trait implementation.

use anyhow::{Result, bail};
use async_trait::async_trait;
use serde_json::json;
use tokio::sync::mpsc;

use crate::channels::traits::{Channel, ChannelMessage, SendMessage};

/// Webhook-driven Nextcloud Talk bot channel backed by the Spreed OCS chat API.
///
/// Inbound room events arrive on the gateway `/nextcloud-talk` webhook route
/// and are parsed via [`NextcloudTalkChannel::parse_webhook_payload`]. Outbound
/// replies post to `/ocs/v2.php/apps/spreed/api/v1/chat/{room}`.
pub struct NextcloudTalkChannel {
    server_root: String,
    bot_app_token: String,
    permitted_actors: Vec<String>,
    http: reqwest::Client,
}

impl NextcloudTalkChannel {
    /// Construct a Nextcloud Talk adapter with base instance URL, app token, and actor allowlist.
    #[must_use]
    pub fn new(base_url: String, app_token: String, allowed_users: Vec<String>) -> Self {
        Self {
            server_root: base_url.trim_end_matches('/').to_owned(),
            bot_app_token: app_token,
            permitted_actors: allowed_users,
            http: reqwest::Client::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_transport(mut self, endpoint: &str, client: reqwest::Client) -> Result<Self> {
        let url = reqwest::Url::parse(endpoint)?;
        anyhow::ensure!(
            url.scheme() == "https"
                && url.host_str() == Some("127.0.0.1")
                && url.port().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/",
            "test transport endpoint must be a bare https://127.0.0.1:<port>/ root"
        );
        self.server_root = endpoint.trim_end_matches('/').to_owned();
        self.http = client;
        Ok(self)
    }

    pub(super) fn allows_actor(&self, actor_id: &str) -> bool {
        self.permitted_actors
            .iter()
            .any(|entry| entry == "*" || entry == actor_id)
    }

    async fn post_room_comment(&self, room_token: &str, text: &str) -> Result<()> {
        let escaped_room = urlencoding::encode(room_token);
        let endpoint = format!(
            "{}/ocs/v2.php/apps/spreed/api/v1/chat/{escaped_room}?format=json",
            self.server_root
        );

        let response = self
            .http
            .post(&endpoint)
            .bearer_auth(&self.bot_app_token)
            .header("OCS-APIRequest", "true")
            .header("Accept", "application/json")
            .json(&json!({ "message": text }))
            .send()
            .await?;

        let status = response.status();
        if status.is_success() {
            return Ok(());
        }

        let detail = response.text().await.unwrap_or_default();
        tracing::error!(status = %status, "Nextcloud Talk OCS chat delivery failed: {detail}");
        bail!("Nextcloud Talk OCS API returned {status}");
    }
}

#[async_trait]
impl Channel for NextcloudTalkChannel {
    fn name(&self) -> &str {
        "nextcloud_talk"
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        self.post_room_comment(&message.recipient, &message.content).await
    }

    async fn listen(&self, _tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        tracing::info!("Nextcloud Talk adapter running in webhook mode (/nextcloud-talk gateway endpoint)");
        std::future::pending::<()>().await;
        Ok(())
    }

    async fn health_check(&self) -> bool {
        let status_endpoint = format!("{}/status.php", self.server_root);
        self.http
            .get(&status_endpoint)
            .send()
            .await
            .is_ok_and(|resp| resp.status().is_success())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_trailing_slash_and_checks_actor_allowlist() {
        let adapter = NextcloudTalkChannel::new(
            "https://nc.example.com///".to_owned(),
            "token-1".to_owned(),
            vec!["prx_operator".to_owned()],
        );
        assert_eq!(adapter.name(), "nextcloud_talk", "channel name must be nextcloud_talk");
        assert_eq!(
            adapter.server_root, "https://nc.example.com",
            "trailing slashes must be stripped from server_root"
        );
        assert!(
            adapter.allows_actor("prx_operator"),
            "listed actor ID must pass allowlist"
        );
        assert!(
            !adapter.allows_actor("unlisted_user"),
            "unlisted actor ID must be denied"
        );

        let wildcard = NextcloudTalkChannel::new(
            "https://nc.example.com".to_owned(),
            "token-1".to_owned(),
            vec!["*".to_owned()],
        );
        assert!(
            wildcard.allows_actor("any_actor"),
            "wildcard allowlist must permit all actors"
        );
    }

    #[test]
    fn test_transport_enforces_https_ipv4_loopback_root() {
        let plain = NextcloudTalkChannel::new("https://nc.example.com".to_owned(), "tok".to_owned(), Vec::new());
        assert!(
            plain
                .with_test_transport("http://127.0.0.1:8080/", reqwest::Client::new())
                .is_err(),
            "non-HTTPS test endpoint must fail"
        );

        let non_root = NextcloudTalkChannel::new("https://nc.example.com".to_owned(), "tok".to_owned(), Vec::new());
        assert!(
            non_root
                .with_test_transport("https://127.0.0.1:8443/subpath", reqwest::Client::new())
                .is_err(),
            "non-root path on test endpoint must fail"
        );

        let valid = NextcloudTalkChannel::new("https://nc.example.com".to_owned(), "tok".to_owned(), Vec::new());
        let wired = valid
            .with_test_transport("https://127.0.0.1:8443/", reqwest::Client::new())
            .expect("test: valid loopback HTTPS root must succeed");
        assert_eq!(wired.server_root, "https://127.0.0.1:8443");
    }
}
