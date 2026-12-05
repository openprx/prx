//! The persistent streamable-HTTP session of each HTTP MCP server.
//!
//! PRX keeps one client per HTTP server and uses it for both tool listing and
//! tool calls. The tools it lists fill the client's `x-mcp-header` cache, so
//! the calls that follow mirror those parameters into `Mcp-Param-*` headers.
//!
//! A session is reused while its URL, its configured headers and its
//! autonomy level (`full`, which selects the HTTP client's address resolver)
//! are unchanged and its transport is open. The headers are keyed by a
//! SHA-256 digest, so a credential change opens a new connection. The level is
//! part of the key, so a client built for Full is never used by a call below
//! Full.
//!
//! The slot lock is held only to get or create the client. Calls then run on
//! the shared `Arc` client concurrently. Header values stay in memory and in
//! the encrypted configuration; nothing in this module formats them.

use super::lifecycle::McpEra;
use super::listen::{self, StaleSet};
use super::{McpClient, McpTool};
use crate::config::McpServerConfig;
use parking_lot::Mutex;
use reqwest013::header::{HeaderName, HeaderValue};
use rmcp::model::Tool;
use rmcp::service::{ClientInitializeError, ServiceError};
use rmcp::transport::streamable_http_client::StreamableHttpError;
use sha2::Digest;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Maximum size (in bytes) of a custom PEM CA certificate bundle read from disk.
pub(crate) const MAX_CA_CERT_BUNDLE_BYTES: usize = 2 * 1024 * 1024;

/// Read a PEM CA certificate bundle from `raw_path` with a 2 MiB size ceiling
/// and symlink-safe canonical opening (`O_NOFOLLOW | O_NONBLOCK` on Unix).
///
/// Error messages never include raw file contents.
pub(crate) fn read_ca_cert_pem_bytes(raw_path: &str) -> anyhow::Result<Vec<u8>> {
    use std::io::Read as _;

    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        anyhow::bail!("CA certificate path must not be empty");
    }

    let canonical = std::fs::canonicalize(trimmed)
        .map_err(|error| anyhow::anyhow!("failed to resolve CA certificate bundle '{trimmed}': {error}"))?;

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(&canonical)
        .map_err(|error| anyhow::anyhow!("failed to open CA certificate bundle '{trimmed}': {error}"))?;

    let metadata = file
        .metadata()
        .map_err(|error| anyhow::anyhow!("failed to inspect CA certificate bundle '{trimmed}': {error}"))?;
    if !metadata.is_file() {
        anyhow::bail!("CA certificate bundle '{trimmed}' must be a regular file");
    }
    if metadata.len() > u64::try_from(MAX_CA_CERT_BUNDLE_BYTES).unwrap_or(u64::MAX) {
        anyhow::bail!("CA certificate bundle '{trimmed}' exceeds maximum size of {MAX_CA_CERT_BUNDLE_BYTES} bytes");
    }

    let max_read = u64::try_from(MAX_CA_CERT_BUNDLE_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut bytes = Vec::new();
    file.take(max_read)
        .read_to_end(&mut bytes)
        .map_err(|error| anyhow::anyhow!("failed to read CA certificate bundle '{trimmed}': {error}"))?;
    if bytes.is_empty() {
        anyhow::bail!("CA certificate bundle '{trimmed}' is empty");
    }
    if bytes.len() > MAX_CA_CERT_BUNDLE_BYTES {
        anyhow::bail!("CA certificate bundle '{trimmed}' exceeds maximum size of {MAX_CA_CERT_BUNDLE_BYTES} bytes");
    }
    Ok(bytes)
}

/// Load one or more PEM-encoded root CA certificates for `reqwest013`.
///
/// Returns an error without leaking file contents if the file is unreadable,
/// oversized, malformed, or contains no PEM certificate blocks.
pub(super) fn load_ca_certificates(raw_path: &str) -> anyhow::Result<Vec<reqwest013::Certificate>> {
    let trimmed = raw_path.trim();
    let pem_bytes = read_ca_cert_pem_bytes(trimmed)?;
    let certs = reqwest013::Certificate::from_pem_bundle(&pem_bytes).map_err(|_| {
        anyhow::anyhow!("CA certificate bundle '{trimmed}' is not valid PEM (certificate contents omitted)")
    })?;
    if certs.is_empty() {
        anyhow::bail!("CA certificate bundle '{trimmed}' contains no PEM certificates");
    }
    Ok(certs)
}

/// One live connection to an HTTP MCP server.
pub(super) struct HttpSession {
    pub(super) url: String,
    pub(super) config_digest: [u8; 32],
    /// The autonomy level the client was built for; part of the reuse key.
    pub(super) full: bool,
    /// The protocol era the server answered with on connect; kept for the
    /// session's lifetime so a reconnect does not probe again.
    pub(super) era: McpEra,
    pub(super) client: Arc<McpClient>,
    /// The list listener (`listen.rs`) of this connection, aborted with it.
    pub(super) tools_listener: Option<tokio::task::AbortHandle>,
}

/// The session slot of one server. Its lock is held only to read or replace
/// the session, never across a call.
pub(super) type HttpSessionSlot = Arc<tokio::sync::Mutex<Option<HttpSession>>>;

/// The slots of every HTTP server of one `McpTool`, by server name.
pub(super) type HttpSessions = Mutex<HashMap<String, HttpSessionSlot>>;

/// Cancel a client when this is its last reference. A client still held by a
/// call in flight is released when that call ends.
async fn close_shared(client: Arc<McpClient>) {
    if let Ok(client) = Arc::try_unwrap(client) {
        let _ = client.cancel().await;
    }
}

/// Stop the listener of a session and close its connection.
async fn close_session(session: HttpSession) {
    if let Some(listener) = session.tools_listener {
        listener.abort();
    }
    close_shared(session.client).await;
}

/// The digest of the configured headers and optional custom CA certificate path
/// used as the HTTP session reuse key. Each part is length-prefixed so changing
/// either any header or `ca_cert_path` opens a fresh TLS session.
pub(super) fn headers_digest(headers: &BTreeMap<String, String>, ca_cert_path: Option<&str>) -> [u8; 32] {
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"prx.mcp.http-headers.v2\0");
    for (name, value) in headers {
        for part in [name.as_str(), value.as_str()] {
            hasher.update(u64::try_from(part.len()).unwrap_or(u64::MAX).to_be_bytes());
            hasher.update(part.as_bytes());
        }
    }
    hasher.update(b"\0ca_cert_path\0");
    match ca_cert_path.map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => {
            hasher.update([1_u8]);
            hasher.update(u64::try_from(path.len()).unwrap_or(u64::MAX).to_be_bytes());
            hasher.update(path.as_bytes());
        }
        None => {
            hasher.update([0_u8]);
        }
    }
    hasher.finalize().into()
}

/// The configured headers as transport headers. Every value is marked
/// sensitive, so the HTTP layer keeps it out of its own debug output. An
/// invalid name or value is refused with an error that names the header,
/// never its value.
fn transport_headers(
    server_name: &str,
    headers: &BTreeMap<String, String>,
) -> anyhow::Result<HashMap<HeaderName, HeaderValue>> {
    let server = server_name.escape_default();
    let mut out = HashMap::with_capacity(headers.len());
    for (name, value) in headers {
        let header = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
            anyhow::anyhow!(
                "MCP server '{server}' has an invalid header name '{}' in mcp.servers.{server}.headers",
                name.escape_default()
            )
        })?;
        let mut header_value = HeaderValue::from_str(value).map_err(|_| {
            anyhow::anyhow!(
                "MCP server '{server}': the value of header '{}' is not a valid HTTP header value",
                name.escape_default()
            )
        })?;
        header_value.set_sensitive(true);
        out.insert(header, header_value);
    }
    Ok(out)
}

/// The error for a 401 or 403 challenge: it names the server and the setting
/// to fill, or, when the server is `credentialed` (its configuration sends
/// headers), says the server rejected that credential. Never the challenge
/// text or a header value.
pub(super) fn with_authorization_hint(server_name: &str, credentialed: bool, error: anyhow::Error) -> anyhow::Error {
    let challenged = error
        .downcast_ref::<ClientInitializeError>()
        .is_some_and(|error| error.auth_challenge().is_some())
        || error
            .downcast_ref::<ServiceError>()
            .is_some_and(|error| error.auth_challenge().is_some());
    if challenged {
        let server = server_name.escape_default();
        if credentialed {
            anyhow::anyhow!(
                "MCP server '{server}' rejected the configured credential (mcp.servers.{server}.headers); \
                 check or replace it"
            )
        } else {
            anyhow::anyhow!("MCP server '{server}' requires authorization: set mcp.servers.{server}.headers")
        }
    } else {
        error
    }
}

/// The slot of `server_name` in `sessions`, created empty on first use.
pub(super) fn slot_for(sessions: &HttpSessions, server_name: &str) -> HttpSessionSlot {
    Arc::clone(
        sessions
            .lock()
            .entry(server_name.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None))),
    )
}

/// The slot of `server_name` with any session it holds closed first, so the
/// next [`acquire`] connects anew (discovery starts from a fresh connection).
pub(super) async fn fresh_slot(sessions: &HttpSessions, server_name: &str) -> HttpSessionSlot {
    let previous = sessions.lock().remove(server_name);
    if let Some(slot) = previous {
        let taken = slot.lock().await.take();
        if let Some(session) = taken {
            close_session(session).await;
        }
    }
    slot_for(sessions, server_name)
}

/// The client to talk to `url` with `server`'s headers at autonomy `full`.
///
/// A session that matches on URL, headers digest and level, and whose
/// transport is open, is reused. Otherwise the old session is replaced by a
/// new connection whose tools are listed once, so the `x-mcp-header` cache is
/// filled; those tools are returned only for a new connection. The slot lock
/// is held while connecting, so concurrent first calls share one connection.
/// Returns the client, the era it answered with and, for a new connection,
/// the listed tools with the `ttlMs` hint of that listing.
pub(super) async fn acquire(
    slot: &HttpSessionSlot,
    server_name: &str,
    url: &str,
    server: &McpServerConfig,
    full: bool,
    era: Option<McpEra>,
    stale: &StaleSet,
) -> anyhow::Result<(Arc<McpClient>, McpEra, Option<(Vec<Tool>, Option<u64>)>)> {
    let ca_cert_path = server
        .ca_cert_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty());
    let digest = headers_digest(&server.headers, ca_cert_path);
    let mut guard = slot.lock().await;
    if let Some(session) = guard.as_ref()
        && session.url == url
        && session.config_digest == digest
        && session.full == full
        && !session.client.is_closed()
        && !session.client.is_transport_closed()
    {
        return Ok((Arc::clone(&session.client), session.era, None));
    }
    if let Some(stale_session) = guard.take() {
        close_session(stale_session).await;
    }
    let headers = transport_headers(server_name, &server.headers)?;
    let (client, learnt) = McpTool::connect_http_retrying(
        server_name,
        url,
        headers,
        server.startup_timeout_ms,
        full,
        era,
        ca_cert_path,
    )
    .await
    .map_err(|error| with_authorization_hint(server_name, !server.headers.is_empty(), error))?;
    // Bounded by the request timeout: discovery holds the lifecycle write lock
    // here. A timeout closes the new connection like a failed listing does,
    // and the slot stays empty.
    let request_timeout = std::time::Duration::from_millis(server.bounded_request_timeout_ms());
    let _trace = super::usage::scope_paginated_request(server_name, "tools/list");
    let listed = match tokio::time::timeout(request_timeout, client.peer().list_all_tools_with_cache_hint()).await {
        Ok(Ok(list)) => (list.items, list.ttl_ms),
        Ok(Err(error)) => {
            let _ = client.cancel().await;
            return Err(with_authorization_hint(
                server_name,
                !server.headers.is_empty(),
                error.into(),
            ));
        }
        Err(_) => {
            let _ = client.cancel().await;
            anyhow::bail!(
                "MCP tool listing timed out after {} ms",
                server.bounded_request_timeout_ms()
            );
        }
    };
    let tools_listener = listen::spawn_list_listener(server_name, client.peer().clone(), learnt, stale);
    let client = Arc::new(client);
    *guard = Some(HttpSession {
        url: url.to_string(),
        config_digest: digest,
        full,
        era: learnt,
        client: Arc::clone(&client),
        tools_listener,
    });
    Ok((client, learnt, Some(listed)))
}

/// Drop the session of `slot` only if it still holds `client`. A transport
/// failure of one call must not tear down a fresh replacement made by another.
pub(super) async fn reset_if_current(slot: &HttpSessionSlot, client: &Arc<McpClient>) {
    let taken = {
        let mut guard = slot.lock().await;
        match guard.as_ref() {
            Some(session) if Arc::ptr_eq(&session.client, client) => guard.take(),
            _ => None,
        }
    };
    if let Some(session) = taken {
        close_session(session).await;
    }
}

/// Close and remove the sessions of `names` (every session when `None`).
/// Returns how many running sessions were closed. The caller holds the
/// lifecycle lock, so no call is in flight through this tool.
pub(super) async fn close_sessions(sessions: &HttpSessions, names: Option<&[String]>) -> usize {
    let slots: Vec<HttpSessionSlot> = {
        let mut map = sessions.lock();
        match names {
            None => map.drain().map(|(_, slot)| slot).collect(),
            Some(names) => names.iter().filter_map(|name| map.remove(name)).collect(),
        }
    };
    let mut closed = 0;
    for slot in slots {
        let session = slot.lock().await.take();
        if let Some(session) = session {
            close_session(session).await;
            closed += 1;
        }
    }
    closed
}

/// Whether a failed call means the transport is gone or stuck, so its session
/// must be reset. Application-level errors keep the session, and so does an
/// HTTP answer with status 429 or 5xx: the server replied, so the connection
/// is sound and the error is returned to the model as a tool error.
pub(super) fn is_transport_failure(error: &ServiceError) -> bool {
    match error {
        ServiceError::TransportSend(_) => !is_http_status_answer(error),
        ServiceError::TransportClosed | ServiceError::Cancelled { .. } | ServiceError::Timeout { .. } => true,
        _ => false,
    }
}

/// Whether a send failure is an HTTP answer with status 429 or 5xx. rmcp keeps
/// the status in the typed `StreamableHttpError::HttpStatus` of the reqwest
/// transport (reqwest 0.13, the same crate as `reqwest013`); it is read from
/// the source chain by type, never from the message text.
fn is_http_status_answer(error: &ServiceError) -> bool {
    let ServiceError::TransportSend(dynamic) = error else {
        return false;
    };
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(dynamic.error.as_ref());
    while let Some(current) = source {
        if let Some(StreamableHttpError::HttpStatus(status)) =
            current.downcast_ref::<StreamableHttpError<reqwest013::Error>>()
        {
            return status.status == 429 || (500..=599).contains(&status.status);
        }
        source = current.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn generate_test_ca_pem(cn: &str) -> String {
        let mut params = rcgen::CertificateParams::new(vec![cn.to_string()]).expect("test: certificate params");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let key_pair = rcgen::KeyPair::generate().expect("test: key pair");
        let cert = params.self_signed(&key_pair).expect("test: self-signed cert");
        cert.pem()
    }

    #[test]
    fn ca_cert_bundle_loads_valid_pem_and_builds_http_client() {
        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let ca_path = dir.path().join("custom-ca.pem");
        let bundle = format!(
            "{}\n{}",
            generate_test_ca_pem("prx-ca-one.local"),
            generate_test_ca_pem("prx-ca-two.local")
        );
        std::fs::write(&ca_path, bundle).expect("test: write valid PEM bundle");

        let ca_path_str = ca_path.to_str().expect("test: utf-8 path");
        let certs = load_ca_certificates(ca_path_str).expect("test: load valid PEM bundle");
        assert_eq!(certs.len(), 2, "expected both PEM root certificates to load");

        let client = super::super::mcp_http_client(true, Some(ca_path_str))
            .expect("test: build MCP HTTP client with custom PEM CA");
        drop(client);
    }

    #[test]
    fn ca_cert_bundle_rejects_invalid_missing_and_oversized_files_without_leaking_contents() {
        let dir = tempfile::TempDir::new().expect("test: temp dir");

        let missing = dir.path().join("does-not-exist.pem");
        let missing_err =
            load_ca_certificates(missing.to_str().expect("test: path")).expect_err("test: missing CA file must fail");
        assert!(
            missing_err
                .to_string()
                .contains("failed to resolve CA certificate bundle"),
            "unexpected missing-file error: {missing_err}"
        );

        let sentinel = "SENTINEL_PRIVATE_PAYLOAD_DO_NOT_ECHO";
        let invalid = dir.path().join("invalid.pem");
        std::fs::write(&invalid, format!("not a pem certificate {sentinel}\n")).expect("test: write invalid PEM");
        let invalid_err =
            load_ca_certificates(invalid.to_str().expect("test: path")).expect_err("test: invalid PEM file must fail");
        let rendered = format!("{invalid_err:#}");
        assert!(
            !rendered.contains(sentinel),
            "invalid PEM error must never leak raw file contents: {rendered}"
        );

        let empty = dir.path().join("empty.pem");
        std::fs::write(&empty, "").expect("test: write empty file");
        let empty_err =
            load_ca_certificates(empty.to_str().expect("test: path")).expect_err("test: empty CA file must fail");
        assert!(
            empty_err.to_string().contains("is empty"),
            "unexpected empty-file error: {empty_err}"
        );

        let oversized = dir.path().join("oversized.pem");
        std::fs::write(&oversized, vec![b'A'; MAX_CA_CERT_BUNDLE_BYTES + 1]).expect("test: write oversized file");
        let oversized_err = load_ca_certificates(oversized.to_str().expect("test: path"))
            .expect_err("test: oversized CA file must fail");
        assert!(
            oversized_err.to_string().contains("exceeds maximum size"),
            "unexpected oversized-file error: {oversized_err}"
        );
    }

    #[test]
    fn ca_cert_path_changes_session_reuse_digest() {
        let mut headers = BTreeMap::new();
        headers.insert("Authorization".to_string(), "Bearer test-token".to_string());

        let none_digest = headers_digest(&headers, None);
        let blank_digest = headers_digest(&headers, Some("   "));
        let ca_a_digest = headers_digest(&headers, Some("/etc/ssl/ca-a.pem"));
        let ca_b_digest = headers_digest(&headers, Some("/etc/ssl/ca-b.pem"));

        assert_eq!(
            none_digest, blank_digest,
            "blank ca_cert_path should normalize identically to None"
        );
        assert_ne!(
            none_digest, ca_a_digest,
            "setting ca_cert_path must invalidate an existing session key"
        );
        assert_ne!(
            ca_a_digest, ca_b_digest,
            "changing ca_cert_path must produce a distinct session reuse digest"
        );
    }
}
