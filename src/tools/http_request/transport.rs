//! HTTP client construction, header redaction, and bounded response streaming.

use super::network::PinnedTarget;
use crate::config::ProxyConfig;
use serde_json::{Value, json};
use std::time::Duration;

/// Service selector key recognized by `proxy.services` for `http_request`.
pub(super) const HTTP_REQUEST_PROXY_SERVICE: &str = "tool.http_request";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const INITIAL_BUFFER_CAP: usize = 64 * 1024;
const TRUNCATION_NOTICE: &str = "\n\n... [Response truncated due to size limit] ...";

/// JSON parameter schema published by `http_request`.
pub(super) fn parameters_contract() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "url": {
                "type": "string",
                "description": "HTTP or HTTPS URL to request"
            },
            "method": {
                "type": "string",
                "enum": ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"],
                "description": "HTTP method (GET, POST, PUT, DELETE, PATCH, HEAD, OPTIONS)",
                "default": "GET"
            },
            "headers": {
                "type": "object",
                "additionalProperties": {"type": "string"},
                "description": "Optional HTTP headers as key-value pairs (e.g., {\"Authorization\": \"Bearer token\", \"Content-Type\": \"application/json\"})",
                "default": {}
            },
            "body": {
                "type": "string",
                "description": "Optional request body (for POST, PUT, PATCH requests)"
            }
        },
        "required": ["url"]
    })
}

/// Parse and validate an HTTP verb string into [`reqwest::Method`].
pub(super) fn parse_http_verb(verb: &str) -> anyhow::Result<reqwest::Method> {
    match verb.to_ascii_uppercase().as_str() {
        "GET" => Ok(reqwest::Method::GET),
        "POST" => Ok(reqwest::Method::POST),
        "PUT" => Ok(reqwest::Method::PUT),
        "DELETE" => Ok(reqwest::Method::DELETE),
        "PATCH" => Ok(reqwest::Method::PATCH),
        "HEAD" => Ok(reqwest::Method::HEAD),
        "OPTIONS" => Ok(reqwest::Method::OPTIONS),
        _ => anyhow::bail!("Unsupported HTTP method: {verb}. Supported: GET, POST, PUT, DELETE, PATCH, HEAD, OPTIONS"),
    }
}

/// Extract string-valued request headers from a JSON object parameter.
pub(super) fn extract_header_pairs(raw_headers: &Value) -> Vec<(String, String)> {
    let Some(map) = raw_headers.as_object() else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(name, val)| val.as_str().map(|s| (name.clone(), s.to_owned())))
        .collect()
}

/// Build a redirect-disabled [`reqwest::Client`] pinned to `target` and applying only explicit `tool.http_request` proxy routing.
pub(super) fn build_pinned_http_client(
    target: &PinnedTarget,
    proxy: &ProxyConfig,
    timeout_secs: Option<u64>,
) -> reqwest::Result<reqwest::Client> {
    let base = reqwest::Client::builder()
        .user_agent(crate::PRX_USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none());
    let with_deadline = match timeout_secs {
        Some(secs) => base.timeout(Duration::from_secs(secs)),
        None => base,
    };
    let pinned = target.pin(with_deadline);
    proxy
        .apply_explicit_selection_to_reqwest_builder(pinned, HTTP_REQUEST_PROXY_SERVICE)
        .build()
}

/// Stream up to `byte_cap` response body bytes and format UTF-8 lossy output with truncation notice.
pub(super) async fn read_capped_body(mut response: reqwest::Response, byte_cap: usize) -> anyhow::Result<String> {
    let mut collected = Vec::with_capacity(byte_cap.min(INITIAL_BUFFER_CAP));
    let mut hit_cap = false;

    while let Some(frame) = response.chunk().await? {
        let budget = byte_cap.saturating_sub(collected.len());
        if frame.len() > budget {
            if let Some(head) = frame.get(..budget) {
                collected.extend_from_slice(head);
            }
            hit_cap = true;
            break;
        }
        collected.extend_from_slice(&frame);
        if collected.len() == byte_cap {
            hit_cap = true;
            break;
        }
    }

    Ok(render_body_bytes(&collected, hit_cap))
}

/// Convert raw response bytes to UTF-8 text and append a truncation marker when `was_truncated` is set.
pub(super) fn render_body_bytes(raw: &[u8], was_truncated: bool) -> String {
    let mut rendered = String::from_utf8_lossy(raw).into_owned();
    if was_truncated {
        rendered.push_str(TRUNCATION_NOTICE);
    }
    rendered
}

/// Format response headers for model output while masking authentication and cookie secrets.
pub(super) fn summarize_response_headers(headers: &reqwest::header::HeaderMap) -> String {
    headers
        .iter()
        .map(|(name, val)| {
            if response_header_is_secret(name.as_str()) {
                format!("{}: ***REDACTED***", name.as_str())
            } else {
                format!("{}: {:?}", name.as_str(), val.to_str().unwrap_or("<non-utf8>"))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn response_header_is_secret(header_name: &str) -> bool {
    let lower = header_name.to_ascii_lowercase();
    [
        "cookie",
        "authorization",
        "x-api-key",
        "x-auth-token",
        "proxy-auth",
        "www-authenticate",
        "x-csrf",
        "x-xsrf",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[cfg(test)]
pub(super) fn redact_request_headers_for_test(pairs: &[(String, String)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, val)| {
            let lower = name.to_ascii_lowercase();
            let secret = ["authorization", "api-key", "apikey", "token", "secret"]
                .iter()
                .any(|needle| lower.contains(needle));
            let shown = if secret {
                "***REDACTED***".to_owned()
            } else {
                val.clone()
            };
            (name.clone(), shown)
        })
        .collect()
}
