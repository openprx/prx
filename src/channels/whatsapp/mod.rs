//! WhatsApp Business Cloud API channel adapter.
//!
//! Inbound messages arrive asynchronously through the HTTP gateway's `/whatsapp`
//! webhook route and are decoded via [`WhatsAppChannel::parse_webhook_payload`].
//! Outbound messages and health probes talk directly to Meta's Graph API v18.0
//! over HTTPS using bearer authentication.

#[cfg(test)]
mod tests;
mod webhook;

use self::webhook::extract_inbound_messages;
use super::traits::{Channel, ChannelMessage, SendMessage};
use async_trait::async_trait;
use serde_json::json;

/// Default Meta Graph API HTTPS origin.
const GRAPH_API_ORIGIN: &str = "https://graph.facebook.com";

/// Graph API version path segment used by Cloud API endpoints.
const GRAPH_API_VERSION: &str = "v18.0";

/// Canonical PRX channel identifier shared by Cloud API and Web adapters.
pub(super) const WHATSAPP_CHANNEL_NAME: &str = "whatsapp";

/// Push-based WhatsApp Business Cloud API channel implementation.
pub struct WhatsAppChannel {
    bearer_token: String,
    phone_number_id: String,
    webhook_verify_token: String,
    permitted_senders: Vec<String>,
    #[cfg(test)]
    loopback_transport: Option<(String, reqwest::Client)>,
}

impl std::fmt::Debug for WhatsAppChannel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WhatsAppChannel")
            .field("bearer_token", &"[REDACTED]")
            .field("phone_number_id", &self.phone_number_id)
            .field("webhook_verify_token", &"[REDACTED]")
            .field("permitted_senders_len", &self.permitted_senders.len())
            .finish_non_exhaustive()
    }
}

impl WhatsAppChannel {
    /// Construct a Cloud API channel bound to a Graph bearer token, phone-number
    /// endpoint ID, Meta webhook challenge token, and caller E.164 allowlist.
    #[must_use]
    pub const fn new(
        access_token: String,
        phone_number_id: String,
        verify_token: String,
        allowed_numbers: Vec<String>,
    ) -> Self {
        Self {
            bearer_token: access_token,
            phone_number_id,
            webhook_verify_token: verify_token,
            permitted_senders: allowed_numbers,
            #[cfg(test)]
            loopback_transport: None,
        }
    }

    /// Bind an owned `https://127.0.0.1:<port>/` TLS test fixture for deterministic
    /// outbound request verification without touching external Graph endpoints.
    #[cfg(test)]
    pub(crate) fn with_test_transport(mut self, endpoint: &str, client: reqwest::Client) -> anyhow::Result<Self> {
        let url = reqwest::Url::parse(endpoint)?;
        let is_loopback_https_root = url.scheme() == "https"
            && url.host_str() == Some("127.0.0.1")
            && url.port().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/";
        anyhow::ensure!(
            is_loopback_https_root,
            "WhatsApp test transport requires an explicit https://127.0.0.1:<port>/ root URL"
        );
        self.loopback_transport = Some((endpoint.trim_end_matches('/').to_owned(), client));
        Ok(self)
    }

    /// Return the configured challenge-verification secret expected from Meta's
    /// `hub.verify_token` query parameter during webhook subscription handshake.
    #[must_use]
    pub fn verify_token(&self) -> &str {
        &self.webhook_verify_token
    }

    /// Extract authorized inbound text messages from a Meta Cloud API webhook body.
    ///
    /// Delivery status receipts, unsupported media payloads, malformed entries,
    /// and senders absent from `allowed_numbers` are skipped.
    #[must_use]
    pub fn parse_webhook_payload(&self, payload: &serde_json::Value) -> Vec<ChannelMessage> {
        extract_inbound_messages(payload, &self.permitted_senders)
    }

    /// Return `true` when `normalized_e164` is authorized by the configured allowlist.
    #[cfg(test)]
    pub(super) fn is_sender_allowed(&self, normalized_e164: &str) -> bool {
        webhook::sender_matches_allowlist(normalized_e164, &self.permitted_senders)
    }

    fn resolve_http_client(&self) -> reqwest::Client {
        #[cfg(test)]
        if let Some((_, ref client)) = self.loopback_transport {
            return client.clone();
        }
        match crate::config::build_runtime_proxy_client("channel.whatsapp") {
            Ok(client) => client,
            Err(err) => {
                tracing::error!(
                    error = %err,
                    "failed to build runtime proxy HTTP client for channel.whatsapp; falling back to direct client"
                );
                reqwest::Client::new()
            }
        }
    }

    const fn api_origin(&self) -> &str {
        #[cfg(test)]
        if let Some((ref origin, _)) = self.loopback_transport {
            return origin.as_str();
        }
        GRAPH_API_ORIGIN
    }

    fn messages_endpoint(&self) -> anyhow::Result<String> {
        let origin = self.api_origin();
        require_tls_origin(origin)?;
        Ok(format!(
            "{origin}/{GRAPH_API_VERSION}/{}/messages",
            self.phone_number_id
        ))
    }

    fn phone_metadata_endpoint(&self) -> anyhow::Result<String> {
        let origin = self.api_origin();
        require_tls_origin(origin)?;
        Ok(format!("{origin}/{GRAPH_API_VERSION}/{}", self.phone_number_id))
    }
}

fn require_tls_origin(url_or_origin: &str) -> anyhow::Result<()> {
    if url_or_origin.starts_with("https://") {
        Ok(())
    } else {
        anyhow::bail!("WhatsApp Cloud API requires an https:// endpoint scheme")
    }
}

/// Meta's outbound `/messages` endpoint expects digits without a leading `'+'`.
fn strip_leading_plus(recipient: &str) -> &str {
    let trimmed = recipient.trim();
    trimmed.strip_prefix('+').unwrap_or(trimmed)
}

#[async_trait]
impl Channel for WhatsAppChannel {
    fn name(&self) -> &str {
        WHATSAPP_CHANNEL_NAME
    }

    async fn send(&self, message: &SendMessage) -> anyhow::Result<()> {
        let endpoint = self.messages_endpoint()?;
        let recipient_digits = strip_leading_plus(&message.recipient);
        let request_payload = json!({
            "messaging_product": "whatsapp",
            "recipient_type": "individual",
            "to": recipient_digits,
            "type": "text",
            "text": {
                "preview_url": false,
                "body": message.content,
            },
        });

        let response = self
            .resolve_http_client()
            .post(&endpoint)
            .bearer_auth(&self.bearer_token)
            .json(&request_payload)
            .send()
            .await
            .map_err(|err| anyhow::anyhow!("WhatsApp Cloud API request transport failure ({})", err.without_url()))?;

        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            tracing::error!(
                status = %status,
                response_body = %detail,
                "WhatsApp Cloud API rejected outbound message"
            );
            anyhow::bail!("WhatsApp Cloud API returned HTTP {status}");
        }

        Ok(())
    }

    async fn listen(&self, _tx: tokio::sync::mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        tracing::info!(
            "WhatsApp Cloud API adapter active in webhook mode; inbound events arrive via the gateway /whatsapp route"
        );
        std::future::pending::<()>().await;
        Ok(())
    }

    async fn health_check(&self) -> bool {
        let Ok(endpoint) = self.phone_metadata_endpoint() else {
            return false;
        };

        self.resolve_http_client()
            .get(&endpoint)
            .bearer_auth(&self.bearer_token)
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
    }
}
