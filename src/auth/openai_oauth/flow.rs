//! OpenAI Sign-in-with-ChatGPT OAuth 2.0 PKCE authorization, loopback callback, and token exchange.

use crate::auth::profiles::TokenSet;
use anyhow::{Context, Result, bail};
use base64::Engine as _;
use chacha20poly1305::aead::{OsRng, rand_core::RngCore as _};
use chrono::Utc;
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Entrypoint client identifier used during initial Sign-in-with-ChatGPT dynamic registration.
pub const OPENAI_OAUTH_DYNAMIC_CLIENT_ID: &str = "dynamic_agent_client";
/// OpenAI interactive authorization endpoint.
pub const OPENAI_OAUTH_AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
/// OpenAI OAuth token exchange and refresh endpoint.
pub const OPENAI_OAUTH_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
/// Loopback callback URI registered for local browser login.
pub const OPENAI_OAUTH_REDIRECT_URI: &str = "http://127.0.0.1:1455/auth/callback";
/// Space-delimited OAuth scopes requested for direct token usage.
pub const OPENAI_OAUTH_SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// Target resource audience for issued OpenAI tokens.
pub const OPENAI_OAUTH_RESOURCE: &str = "https://api.openai.com/v1";
/// Agent hint passed during dynamic client registration.
pub const OPENAI_AGENT_NAME_HINT: &str = "prx";
/// Profile metadata key storing the issued `oaiapp_` client identifier.
pub const OPENAI_CLIENT_ID_METADATA: &str = "oai_client_id";

const LOOPBACK_LISTEN_ADDR: &str = "127.0.0.1:1455";
const HOST_ID_FILENAME: &str = "openai-host-id";
const ISSUED_CLIENT_PREFIX: &str = "oaiapp_";
const CALLBACK_READ_CAP: usize = 8192;
const CALLBACK_DONE_HTML: &str =
    "<html><body><h2>OpenPRX login complete</h2><p>You can close this tab.</p></body></html>";

/// PKCE verifier, S256 challenge, CSRF state, and OIDC nonce for one login session.
#[derive(Debug, Clone)]
pub struct PkceState {
    pub code_verifier: String,
    pub code_challenge: String,
    pub state: String,
    pub nonce: String,
}

/// Device authorization payload shape retained for CLI error-surface parity.
#[derive(Debug, Clone)]
pub struct DeviceCodeStart {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    pub interval: u64,
    pub message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OAuthTokenPayload {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

/// Generate fresh cryptographic PKCE S256 parameters and CSRF/nonce values.
pub fn generate_pkce_state() -> PkceState {
    let verifier = random_url_token(64);
    let challenge_hash = Sha256::digest(verifier.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(challenge_hash);

    PkceState {
        code_verifier: verifier,
        code_challenge: challenge,
        state: random_url_token(24),
        nonce: random_url_token(24),
    }
}

/// Construct the browser authorization URL for Sign-in-with-ChatGPT.
pub fn build_authorize_url(
    pkce: &PkceState,
    host_id: &str,
    saved_client_id: Option<&str>,
    id_token_hint: Option<&str>,
) -> String {
    let effective_client_id = saved_client_id
        .map(str::trim)
        .filter(|candidate| candidate.starts_with(ISSUED_CLIENT_PREFIX))
        .unwrap_or(OPENAI_OAUTH_DYNAMIC_CLIENT_ID);

    let mut query = BTreeMap::from([
        ("response_type", "code"),
        ("client_id", effective_client_id),
        ("redirect_uri", OPENAI_OAUTH_REDIRECT_URI),
        ("scope", OPENAI_OAUTH_SCOPE),
        ("resource", OPENAI_OAUTH_RESOURCE),
        ("code_challenge", pkce.code_challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", pkce.state.as_str()),
        ("nonce", pkce.nonce.as_str()),
        ("ext_agent_host_id", host_id),
    ]);

    if effective_client_id == OPENAI_OAUTH_DYNAMIC_CLIENT_ID {
        query.insert("agent_name_hint", OPENAI_AGENT_NAME_HINT);
    }
    if let Some(hint) = id_token_hint.map(str::trim).filter(|s| !s.is_empty()) {
        query.insert("id_token_hint", hint);
    }

    let query_string = query
        .into_iter()
        .map(|(name, val)| format!("{}={}", percent_encode_component(name), percent_encode_component(val)))
        .collect::<Vec<_>>()
        .join("&");

    format!("{OPENAI_OAUTH_AUTHORIZE_URL}?{query_string}")
}

/// Exchange an authorization code and PKCE verifier for an OpenAI OAuth [`TokenSet`].
pub async fn exchange_code_for_tokens(
    http: &Client,
    auth_code: &str,
    pkce: &PkceState,
    client_id: &str,
) -> Result<TokenSet> {
    let params = [
        ("grant_type", "authorization_code"),
        ("code", auth_code),
        ("client_id", client_id),
        ("redirect_uri", OPENAI_OAUTH_REDIRECT_URI),
        ("code_verifier", pkce.code_verifier.as_str()),
        ("resource", OPENAI_OAUTH_RESOURCE),
    ];

    let endpoint = crate::providers::token_host(OPENAI_OAUTH_TOKEN_URL);
    let reply = http
        .post(endpoint)
        .form(&params)
        .send()
        .await
        .context("OpenAI OAuth authorization-code request failed to send")?;

    decode_token_reply(reply).await
}

/// Exchange a stored refresh token for a fresh OpenAI OAuth [`TokenSet`].
pub async fn refresh_access_token(http: &Client, refresh_token: &str, client_id: &str) -> Result<TokenSet> {
    let params = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("client_id", client_id),
        ("resource", OPENAI_OAUTH_RESOURCE),
    ];

    let endpoint = crate::providers::token_host(OPENAI_OAUTH_TOKEN_URL);
    let reply = http
        .post(endpoint)
        .form(&params)
        .send()
        .await
        .context("OpenAI OAuth token-refresh request failed to send")?;

    decode_token_reply(reply).await
}

/// Device-code login is intentionally disabled for OpenAI Sign-in-with-ChatGPT.
pub fn start_device_code_flow(_http: &Client) -> Result<DeviceCodeStart> {
    bail!("{}", crate::auth::terms::OPENAI_DEVICE_CODE_UNSUPPORTED)
}

/// Device-code polling is intentionally disabled for OpenAI Sign-in-with-ChatGPT.
pub fn poll_device_code_tokens(_http: &Client, _session: &DeviceCodeStart) -> Result<TokenSet> {
    bail!("{}", crate::auth::terms::OPENAI_DEVICE_CODE_UNSUPPORTED)
}

/// Listen on `127.0.0.1:1455` for a single browser OAuth redirect, validate `expected_state`,
/// answer with a completion page, and return the raw HTTP request target (`path?query`).
pub async fn receive_loopback_code(expected_state: &str, deadline: Duration) -> Result<String> {
    let acceptor = TcpListener::bind(LOOPBACK_LISTEN_ADDR)
        .await
        .with_context(|| format!("Unable to bind local OAuth callback port {LOOPBACK_LISTEN_ADDR}"))?;

    let (mut socket, _peer) = tokio::time::timeout(deadline, acceptor.accept())
        .await
        .context("Timed out waiting for local browser OAuth callback")?
        .context("Failed accepting local browser OAuth connection")?;

    let mut raw_buf = [0_u8; CALLBACK_READ_CAP];
    let n = socket
        .read(&mut raw_buf)
        .await
        .context("Failed reading local browser OAuth HTTP request")?;

    let captured = raw_buf
        .get(..n)
        .ok_or_else(|| anyhow::anyhow!("OAuth callback read length out of bounds"))?;
    let text = String::from_utf8_lossy(captured);
    let request_line = text
        .lines()
        .next()
        .ok_or_else(|| anyhow::anyhow!("Empty HTTP request received on OAuth callback"))?;
    let request_target = request_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("HTTP request line on OAuth callback lacks target URI"))?
        .to_owned();

    let _verified_code = parse_code_from_redirect(&request_target, Some(expected_state))?;

    let http_reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        CALLBACK_DONE_HTML.len(),
        CALLBACK_DONE_HTML
    );
    if let Err(err) = socket.write_all(http_reply.as_bytes()).await {
        tracing::debug!("ignoring OAuth callback HTML write error: {err}");
    }

    Ok(request_target)
}

/// Read or initialize the persistent `urn:uuid:...` host identifier in `state_dir`.
pub fn load_or_create_host_id(state_dir: &Path) -> Result<String> {
    let id_file = state_dir.join(HOST_ID_FILENAME);
    if let Ok(stored) = std::fs::read_to_string(&id_file) {
        let clean = stored.trim();
        if !clean.is_empty() {
            return Ok(clean.to_owned());
        }
    }

    if let Some(dir) = id_file.parent() {
        crate::util::create_secret_dir_all(dir)?;
    }

    let generated = format!("urn:uuid:{}", uuid::Uuid::new_v4());
    std::fs::write(&id_file, &generated)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Err(err) = std::fs::set_permissions(&id_file, std::fs::Permissions::from_mode(0o600)) {
            tracing::warn!(path = %id_file.display(), "failed to restrict host-id permissions: {err}");
        }
    }
    Ok(generated)
}

/// Extract a dynamically issued `oaiapp_...` client ID from a callback URL or query string.
pub fn issued_client_id_from_callback(callback_input: &str) -> Option<String> {
    let query_part = callback_input
        .split_once('?')
        .map_or(callback_input, |(_prefix, qs)| qs);
    decode_query_map(query_part)
        .remove("client_id")
        .map(|val| val.trim().to_owned())
        .filter(|val| val.starts_with(ISSUED_CLIENT_PREFIX))
}

/// Parse an authorization `code` from either a full redirect URL, a relative callback URI,
/// or a raw pasted authorization code, verifying `expected_state` in constant time when present.
pub fn parse_code_from_redirect(raw_input: &str, expected_state: Option<&str>) -> Result<String> {
    let cleaned = raw_input.trim();
    if cleaned.is_empty() {
        bail!("No OAuth code provided");
    }

    let query_str = cleaned.split_once('?').map_or(cleaned, |(_left, right)| right);
    let fields = decode_query_map(query_str);
    let looks_like_callback = cleaned.contains('?')
        || fields.contains_key("code")
        || fields.contains_key("state")
        || fields.contains_key("error");

    if let Some(error_code) = fields.get("error") {
        let detail = fields
            .get("error_description")
            .map_or("OAuth authorization failed", String::as_str);
        bail!("OpenAI OAuth error: {error_code} ({detail})");
    }

    if let Some(required_state) = expected_state {
        match fields.get("state") {
            Some(actual_state) => {
                if !crate::security::pairing::constant_time_eq(actual_state, required_state) {
                    bail!("OAuth state mismatch");
                }
            }
            None if looks_like_callback => {
                bail!("Missing OAuth state in callback");
            }
            None => {}
        }
    }

    if let Some(code) = fields.get("code") {
        return Ok(code.clone());
    }

    if !looks_like_callback {
        return Ok(cleaned.to_owned());
    }

    bail!("Missing OAuth code in callback")
}

async fn decode_token_reply(reply: reqwest::Response) -> Result<TokenSet> {
    let status = reply.status();
    if !status.is_success() {
        let err_text = reply.text().await.unwrap_or_default();
        bail!("OpenAI OAuth token request failed ({status}): {err_text}");
    }

    let parsed: OAuthTokenPayload = reply
        .json()
        .await
        .context("Invalid JSON payload in OpenAI OAuth token response")?;

    let expires_at = parsed
        .expires_in
        .filter(|&ttl| ttl > 0)
        .map(|ttl| Utc::now() + chrono::Duration::seconds(ttl));

    Ok(TokenSet {
        access_token: parsed.access_token,
        refresh_token: parsed.refresh_token,
        id_token: parsed.id_token,
        expires_at,
        token_type: parsed.token_type,
        scope: parsed.scope,
    })
}

fn random_url_token(num_bytes: usize) -> String {
    let mut buf = vec![0_u8; num_bytes];
    OsRng.fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

fn percent_encode_component(raw: &str) -> String {
    let mut encoded = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn decode_query_map(query: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for segment in query.split('&') {
        if segment.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = segment.split_once('=').unwrap_or((segment, ""));
        map.insert(percent_decode_component(raw_k), percent_decode_component(raw_v));
    }
    map
}

fn decode_hex_pair(high: u8, low: u8) -> Option<u8> {
    let hi = char::from(high).to_digit(16)?;
    let lo = char::from(low).to_digit(16)?;
    u8::try_from(hi * 16 + lo).ok()
}

fn percent_decode_component(encoded: &str) -> String {
    let src = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(src.len());
    let mut cursor = 0;

    while let Some(&b) = src.get(cursor) {
        if b == b'%'
            && let (Some(&hi), Some(&lo)) = (src.get(cursor + 1), src.get(cursor + 2))
            && let Some(oct) = decode_hex_pair(hi, lo)
        {
            decoded.push(oct);
            cursor += 3;
            continue;
        }
        decoded.push(if b == b'+' { b' ' } else { b });
        cursor += 1;
    }

    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_pkce_parameters_meet_rfc7636_bounds() {
        let state = generate_pkce_state();
        assert!(
            state.code_verifier.len() >= 43,
            "RFC 7636 requires verifier length >= 43 chars"
        );
        assert!(!state.code_challenge.is_empty(), "S256 challenge must be populated");
        assert!(!state.state.is_empty(), "CSRF state must be populated");
    }

    #[test]
    fn redirect_parser_extracts_verified_code() {
        let extracted =
            parse_code_from_redirect("http://127.0.0.1:1455/auth/callback?code=abc123&state=xyz", Some("xyz"))
                .expect("test: valid callback URL");
        assert_eq!(extracted, "abc123", "code query field must be returned");
    }

    #[test]
    fn redirect_parser_passes_through_bare_code() {
        let extracted = parse_code_from_redirect("raw-code", None).expect("test: bare code");
        assert_eq!(extracted, "raw-code", "plain pasted code must pass through");
    }

    #[test]
    fn redirect_parser_refuses_mismatched_state() {
        let err = parse_code_from_redirect("/auth/callback?code=x&state=a", Some("b"))
            .expect_err("test: state mismatch must fail");
        assert!(
            err.to_string().contains("state mismatch"),
            "error must report state mismatch: {err}"
        );
    }

    #[test]
    fn redirect_parser_surfaces_oauth_error_parameter() {
        let err = parse_code_from_redirect(
            "/auth/callback?error=access_denied&error_description=user+cancelled",
            Some("xyz"),
        )
        .expect_err("test: error callback must fail");
        assert!(
            err.to_string().contains("OpenAI OAuth error: access_denied"),
            "error must include provider error code: {err}"
        );
    }
}
