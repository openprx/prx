//! Authenticated HTTPS transport and credential redaction for Composio API requests.

use anyhow::Context;
use reqwest::{Client, Response};
use serde::de::DeserializeOwned;

/// Production Composio REST endpoint origin.
pub(super) const PRODUCTION_COMPOSIO_ORIGIN: &str = "https://backend.composio.dev";

/// Dead loopback HTTPS origin enforced during unit tests (D-081) so tests never
/// transmit requests to external SaaS infrastructure.
#[cfg(test)]
pub(super) const TEST_LOOPBACK_ORIGIN: &str = "https://127.0.0.1:9";

/// Maximum character count retained from upstream error messages after redaction.
const MAX_DIAGNOSTIC_CHARS: usize = 220;

/// Select the active default Composio API origin for the current build profile.
#[cfg(not(test))]
pub(super) const fn default_api_origin() -> &'static str {
    PRODUCTION_COMPOSIO_ORIGIN
}

#[cfg(test)]
pub(super) const fn default_api_origin() -> &'static str {
    TEST_LOOPBACK_ORIGIN
}

/// Reject any target URL that does not use an explicit `https://` scheme before
/// any credential header is constructed or attached.
pub(super) fn enforce_https_scheme(endpoint_url: &str) -> anyhow::Result<()> {
    let trimmed = endpoint_url.trim();
    if !trimmed.starts_with("https://") {
        anyhow::bail!("Composio transport refuses non-HTTPS endpoint: scheme must be https://");
    }
    let host_part = trimmed.strip_prefix("https://").unwrap_or_default();
    if host_part.is_empty() || host_part.starts_with('/') {
        anyhow::bail!("Composio transport refuses malformed HTTPS endpoint without a host");
    }
    Ok(())
}

/// Opaque in-memory holder for the Composio API key that always formats as `[REDACTED]`.
pub(super) struct RedactedApiCredential(String);

impl RedactedApiCredential {
    pub(super) fn new(secret: &str) -> Self {
        Self(secret.to_owned())
    }

    /// Borrow the raw secret solely for attaching the `x-api-key` header over verified HTTPS.
    fn header_secret(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for RedactedApiCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RedactedApiCredential([REDACTED])")
    }
}

/// HTTPS transport client for Composio v3 and v2 REST endpoints.
pub(super) struct ComposioHttpTransport {
    credential: RedactedApiCredential,
    #[cfg(test)]
    custom_endpoint: Option<(Client, String)>,
}

impl std::fmt::Debug for ComposioHttpTransport {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ComposioHttpTransport")
            .field("credential", &self.credential)
            .field("origin", &self.origin())
            .finish_non_exhaustive()
    }
}

impl ComposioHttpTransport {
    pub(super) fn new(api_key: &str) -> Self {
        Self {
            credential: RedactedApiCredential::new(api_key),
            #[cfg(test)]
            custom_endpoint: None,
        }
    }

    #[cfg(test)]
    pub(super) fn with_override(mut self, client: Client, origin: String) -> Self {
        self.custom_endpoint = Some((client, origin));
        self
    }

    pub(super) const fn origin(&self) -> &str {
        #[cfg(test)]
        if let Some((_, ref base)) = self.custom_endpoint {
            return base.as_str();
        }
        default_api_origin()
    }

    fn build_client(&self) -> Client {
        #[cfg(test)]
        if let Some((ref client, _)) = self.custom_endpoint {
            return client.clone();
        }
        match crate::config::build_runtime_proxy_client_with_timeouts("tool.composio", 60, 10) {
            Ok(configured) => configured,
            Err(err) => {
                tracing::warn!("tool.composio proxy client construction failed, using default client: {err}");
                Client::new()
            }
        }
    }

    pub(super) fn endpoint_url(&self, path: &str) -> String {
        let base = self.origin().trim_end_matches('/');
        let suffix = path.trim_start_matches('/');
        format!("{base}/{suffix}")
    }

    /// Perform an authenticated HTTPS GET with optional query pairs and decode the JSON body.
    pub(super) async fn get_json<T: DeserializeOwned>(
        &self,
        path: &str,
        query_pairs: &[(String, String)],
        operation_label: &str,
    ) -> anyhow::Result<T> {
        let full_url = self.endpoint_url(path);
        enforce_https_scheme(&full_url)?;

        let mut builder = self
            .build_client()
            .get(&full_url)
            .header("x-api-key", self.credential.header_secret());
        if !query_pairs.is_empty() {
            builder = builder.query(query_pairs);
        }

        let response = builder.send().await.map_err(|err| {
            anyhow::anyhow!(
                "{operation_label} transport failure: {}",
                self.scrub_text(&err.to_string())
            )
        })?;
        self.decode_json_response(response, operation_label).await
    }

    /// Perform an authenticated HTTPS POST with a JSON payload and decode the JSON response.
    pub(super) async fn post_json<T: DeserializeOwned>(
        &self,
        path: &str,
        payload: &serde_json::Value,
        operation_label: &str,
    ) -> anyhow::Result<T> {
        let full_url = self.endpoint_url(path);
        enforce_https_scheme(&full_url)?;

        let response = self
            .build_client()
            .post(&full_url)
            .header("x-api-key", self.credential.header_secret())
            .json(payload)
            .send()
            .await
            .map_err(|err| {
                anyhow::anyhow!(
                    "{operation_label} transport failure: {}",
                    self.scrub_text(&err.to_string())
                )
            })?;
        self.decode_json_response(response, operation_label).await
    }

    async fn decode_json_response<T: DeserializeOwned>(
        &self,
        response: Response,
        operation_label: &str,
    ) -> anyhow::Result<T> {
        let status = response.status();
        if !status.is_success() {
            let raw_body = response.text().await.unwrap_or_default();
            let summary = self.describe_http_failure(status.as_u16(), &raw_body);
            anyhow::bail!("{operation_label} failed ({summary})");
        }
        response
            .json::<T>()
            .await
            .with_context(|| format!("failed decoding JSON payload from {operation_label}"))
    }

    pub(super) fn scrub_text(&self, raw: &str) -> String {
        redact_diagnostic_text(raw, self.credential.header_secret())
    }

    fn describe_http_failure(&self, status_code: u16, raw_body: &str) -> String {
        if raw_body.trim().is_empty() {
            return format!("HTTP {status_code}");
        }
        if let Some(detail) = parse_upstream_error_detail(raw_body) {
            let cleaned = self.scrub_text(&detail);
            if !cleaned.is_empty() {
                return format!("HTTP {status_code}: {cleaned}");
            }
        }
        format!("HTTP {status_code}")
    }
}

/// Extract a human-readable error message from common JSON error envelopes.
pub(super) fn parse_upstream_error_detail(raw_body: &str) -> Option<String> {
    let doc: serde_json::Value = serde_json::from_str(raw_body).ok()?;
    doc.pointer("/error/message")
        .and_then(serde_json::Value::as_str)
        .or_else(|| doc.get("message").and_then(serde_json::Value::as_str))
        .or_else(|| doc.get("detail").and_then(serde_json::Value::as_str))
        .map(str::to_owned)
}

/// Scrub credential echoes and sensitive account/entity field identifiers from diagnostics.
pub(super) fn redact_diagnostic_text(message: &str, raw_secret: &str) -> String {
    let mut cleaned = message.replace(['\r', '\n'], " ");
    if !raw_secret.is_empty() {
        cleaned = cleaned.replace(raw_secret, "[REDACTED]");
    }
    for sensitive_token in [
        "connected_account_id",
        "connectedAccountId",
        "entity_id",
        "entityId",
        "user_id",
        "userId",
    ] {
        cleaned = cleaned.replace(sensitive_token, "[REDACTED]");
    }

    let total_chars = cleaned.chars().count();
    if total_chars <= MAX_DIAGNOSTIC_CHARS {
        return cleaned;
    }
    let prefix: String = cleaned.chars().take(MAX_DIAGNOSTIC_CHARS).collect();
    format!("{prefix}...")
}
