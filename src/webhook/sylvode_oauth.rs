//! OAuth 2.1 silent `refresh_token` exchange helper for the native Sylvode
//! connector (`POST <base_url>/api/v1/oauth/token`).

use anyhow::{Context, Result, bail};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::Deserialize;
use std::time::Duration;
use zeroize::Zeroizing;

/// Default OAuth 2.1 `client_id` used when `[webhook.sylvode].oauth_client_id` is unset.
pub const DEFAULT_SYLVODE_OAUTH_CLIENT_ID: &str = "ramflux";

const REFRESH_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REFRESH_RESPONSE_BYTES: usize = 64 * 1024;

/// Freshly rotated OAuth 2.1 tokens returned by `POST /api/v1/oauth/token`.
pub struct RefreshedOAuthTokens {
    pub access_token: Zeroizing<String>,
    pub refresh_token: Option<Zeroizing<String>>,
}

#[derive(Deserialize)]
struct OAuthTokenResponse {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
}

/// Derive the RFC 8707 `resource` indicator for Sylvode OAuth token exchanges.
#[must_use]
pub fn default_oauth_resource(base_url: &reqwest::Url, configured: Option<&str>) -> String {
    if let Some(explicit) = configured.map(str::trim).filter(|value| !value.is_empty()) {
        return explicit.to_owned();
    }
    let mut resource = base_url.clone();
    resource.set_query(None);
    resource.set_fragment(None);
    let trimmed = resource.as_str().trim_end_matches('/');
    format!("{trimmed}/api")
}

/// Exchange `refresh_token` for a new OAuth 2.1 access token (and optional
/// rotated refresh token) via `POST <base_url>/api/v1/oauth/token`.
///
/// Never includes credentials in error messages or logs.
pub async fn exchange_refresh_token(
    http: &reqwest::Client,
    token_url: reqwest::Url,
    client_id: &str,
    resource: &str,
    refresh_token: &str,
) -> Result<RefreshedOAuthTokens> {
    let trimmed_refresh = refresh_token.trim();
    if trimmed_refresh.is_empty() {
        bail!("sylvode refresh_token must not be empty");
    }
    let effective_client_id = if client_id.trim().is_empty() {
        DEFAULT_SYLVODE_OAUTH_CLIENT_ID
    } else {
        client_id.trim()
    };

    let form_body = [
        ("grant_type", "refresh_token"),
        ("client_id", effective_client_id),
        ("refresh_token", trimmed_refresh),
        ("resource", resource.trim()),
    ];

    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded"),
    );

    let mut response = http
        .post(token_url)
        .headers(headers)
        .timeout(REFRESH_TIMEOUT)
        .form(&form_body)
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .context("sylvode OAuth refresh_token request failed")?;

    let status = response.status();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)
        .context("failed to read sylvode OAuth refresh response")?
    {
        if body.len().saturating_add(chunk.len()) > MAX_REFRESH_RESPONSE_BYTES {
            bail!("sylvode OAuth refresh response exceeded {MAX_REFRESH_RESPONSE_BYTES} bytes");
        }
        body.extend_from_slice(&chunk);
    }

    if !status.is_success() {
        bail!("sylvode OAuth refresh_token rejected with HTTP {}", status.as_u16());
    }

    let parsed: OAuthTokenResponse = serde_json::from_slice(&body)
        .map_err(|error| anyhow::anyhow!("malformed sylvode OAuth refresh response: {:?}", error.classify()))?;
    let access_token = parsed.access_token.trim();
    if access_token.is_empty() {
        bail!("sylvode OAuth refresh response omitted access_token");
    }
    let rotated_refresh = parsed
        .refresh_token
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(Zeroizing::new);

    Ok(RefreshedOAuthTokens {
        access_token: Zeroizing::new(access_token.to_owned()),
        refresh_token: rotated_refresh,
    })
}
