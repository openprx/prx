//! HTTP client and `Channel` trait implementation for the Linq Partner v3 API.

use anyhow::{Result, bail};
use async_trait::async_trait;
use reqwest::StatusCode;
use serde_json::json;
use tokio::sync::mpsc;

use crate::channels::traits::{Channel, ChannelMessage, SendMessage};

const PARTNER_V3_ROOT: &str = "https://api.linqapp.com/api/partner/v3";

/// Push-webhook channel backed by the Linq Partner v3 REST surface (iMessage, RCS, SMS).
///
/// Inbound deliveries enter through the gateway `/linq` webhook route and are
/// decoded via [`LinqChannel::parse_webhook_payload`]. Outbound turns post to
/// existing conversation threads or open a new conversation on HTTP 404.
pub struct LinqChannel {
    bearer_token: String,
    sender_phone: String,
    permitted_senders: Vec<String>,
    http: reqwest::Client,
    #[cfg(test)]
    loopback_api_root: Option<String>,
}

impl LinqChannel {
    /// Create a Linq Partner v3 adapter with credentials, sender E.164 number, and allowlist.
    #[must_use]
    pub fn new(api_token: String, from_phone: String, allowed_senders: Vec<String>) -> Self {
        Self {
            bearer_token: api_token,
            sender_phone: from_phone,
            permitted_senders: allowed_senders,
            http: reqwest::Client::new(),
            #[cfg(test)]
            loopback_api_root: None,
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
            "test transport endpoint must be an bare https://127.0.0.1:<port>/ root"
        );
        self.loopback_api_root = Some(format!("{}/api/partner/v3", endpoint.trim_end_matches('/')));
        self.http = client;
        Ok(self)
    }

    /// Configured outbound sender phone number.
    #[must_use]
    pub fn phone_number(&self) -> &str {
        &self.sender_phone
    }

    pub(super) fn allows_sender(&self, normalized_phone: &str) -> bool {
        self.permitted_senders
            .iter()
            .any(|entry| entry == "*" || entry == normalized_phone)
    }

    const fn api_root(&self) -> &str {
        #[cfg(test)]
        if let Some(ref root) = self.loopback_api_root {
            return root.as_str();
        }
        PARTNER_V3_ROOT
    }

    async fn post_to_existing_chat(&self, target: &str, text: &str) -> Result<Option<()>> {
        let endpoint = format!("{}/chats/{target}/messages", self.api_root());
        let payload = json!({
            "message": {
                "parts": [
                    {
                        "type": "text",
                        "value": text,
                    }
                ]
            }
        });

        let response = self
            .http
            .post(&endpoint)
            .bearer_auth(&self.bearer_token)
            .json(&payload)
            .send()
            .await?;

        let status = response.status();
        if status.is_success() {
            return Ok(Some(()));
        }
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }

        let detail = response.text().await.unwrap_or_default();
        tracing::error!(status = %status, "Linq message delivery rejected: {detail}");
        bail!("Linq Partner API returned {status}");
    }

    async fn create_chat_with_message(&self, recipient_phone: &str, text: &str) -> Result<()> {
        let endpoint = format!("{}/chats", self.api_root());
        let payload = json!({
            "from": self.sender_phone,
            "to": [recipient_phone],
            "message": {
                "parts": [
                    {
                        "type": "text",
                        "value": text,
                    }
                ]
            }
        });

        let response = self
            .http
            .post(&endpoint)
            .bearer_auth(&self.bearer_token)
            .json(&payload)
            .send()
            .await?;

        let status = response.status();
        if status.is_success() {
            return Ok(());
        }

        let detail = response.text().await.unwrap_or_default();
        tracing::error!(status = %status, "Linq chat creation rejected: {detail}");
        bail!("Linq Partner API returned {status}");
    }
}

#[async_trait]
impl Channel for LinqChannel {
    fn name(&self) -> &str {
        "linq"
    }

    async fn send(&self, message: &SendMessage) -> Result<()> {
        if self
            .post_to_existing_chat(&message.recipient, &message.content)
            .await?
            .is_some()
        {
            return Ok(());
        }
        self.create_chat_with_message(&message.recipient, &message.content)
            .await
    }

    async fn listen(&self, _tx: mpsc::Sender<ChannelMessage>) -> Result<()> {
        tracing::info!("Linq adapter running in webhook mode (/linq gateway endpoint)");
        std::future::pending::<()>().await;
        Ok(())
    }

    async fn health_check(&self) -> bool {
        let endpoint = format!("{}/phonenumbers", self.api_root());
        self.http
            .get(&endpoint)
            .bearer_auth(&self.bearer_token)
            .send()
            .await
            .is_ok_and(|resp| resp.status().is_success())
    }

    async fn start_typing(&self, recipient: &str) -> Result<()> {
        let endpoint = format!("{}/chats/{recipient}/typing", self.api_root());
        let response = self.http.post(&endpoint).bearer_auth(&self.bearer_token).send().await?;
        if !response.status().is_success() {
            tracing::debug!(status = %response.status(), "Linq typing start indicator returned non-2xx");
        }
        Ok(())
    }

    async fn stop_typing(&self, recipient: &str) -> Result<()> {
        let endpoint = format!("{}/chats/{recipient}/typing", self.api_root());
        let response = self
            .http
            .delete(&endpoint)
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        if !response.status().is_success() {
            tracing::debug!(status = %response.status(), "Linq typing stop indicator returned non-2xx");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_metadata_and_phone_accessor() {
        let adapter = LinqChannel::new(
            "fixture-token".to_owned(),
            "+15550101234".to_owned(),
            vec!["+15550109999".to_owned()],
        );
        assert_eq!(adapter.name(), "linq", "channel identifier must be linq");
        assert_eq!(
            adapter.phone_number(),
            "+15550101234",
            "phone_number must return configured sender number"
        );
    }

    #[test]
    fn sender_allowlist_enforces_exact_wildcard_and_empty_policies() {
        let exact = LinqChannel::new(
            "tok".to_owned(),
            "+15550001111".to_owned(),
            vec!["+15550002222".to_owned()],
        );
        assert!(exact.allows_sender("+15550002222"), "listed number must be permitted");
        assert!(!exact.allows_sender("+15550003333"), "unlisted number must be rejected");

        let wildcard = LinqChannel::new("tok".to_owned(), "+15550001111".to_owned(), vec!["*".to_owned()]);
        assert!(
            wildcard.allows_sender("+15559998888"),
            "wildcard entry must allow any E.164 sender"
        );

        let deny_all = LinqChannel::new("tok".to_owned(), "+15550001111".to_owned(), Vec::new());
        assert!(
            !deny_all.allows_sender("+15550002222"),
            "empty allowlist must deny every sender"
        );
    }

    #[test]
    fn test_transport_rejects_non_loopback_or_non_https_urls() {
        let adapter = LinqChannel::new("tok".to_owned(), "+15550001111".to_owned(), Vec::new());
        assert!(
            adapter
                .with_test_transport("http://127.0.0.1:8443/", reqwest::Client::new())
                .is_err(),
            "plain HTTP transport must be rejected"
        );

        let adapter_remote = LinqChannel::new("tok".to_owned(), "+15550001111".to_owned(), Vec::new());
        assert!(
            adapter_remote
                .with_test_transport("https://example.com:8443/", reqwest::Client::new())
                .is_err(),
            "remote host transport must be rejected"
        );

        let adapter_valid = LinqChannel::new("tok".to_owned(), "+15550001111".to_owned(), Vec::new());
        let configured = adapter_valid
            .with_test_transport("https://127.0.0.1:9443/", reqwest::Client::new())
            .expect("test: loopback HTTPS root must be accepted");
        assert_eq!(
            configured.api_root(),
            "https://127.0.0.1:9443/api/partner/v3",
            "api_root must rewrite to loopback Partner v3 path"
        );
    }
}
