//! `HttpRequestTool` implementation and autonomy-scoped URL admission checks.

use super::network::{
    PinnedTarget, call_is_full, extract_host, is_private_or_local_host, is_unroutable_host, resolve_pinned_target,
};
use super::transport::{
    build_pinned_http_client, extract_header_pairs, parameters_contract, parse_http_verb, read_capped_body,
    summarize_response_headers,
};
use crate::config::ProxyConfig;
use crate::security::SecurityPolicy;
use crate::tools::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::net::Ipv6Addr;
use std::sync::Arc;

const TOOL_NAME: &str = "http_request";
const TOOL_DESCRIPTION: &str = "Make unrestricted HTTP requests. Supports GET, POST, PUT, DELETE, PATCH, HEAD, and OPTIONS methods. \
     Connects directly to the checked public address of the host (private and local addresses are refused, \
     redirects are not followed); a proxy is used only when the operator lists tool.http_request in proxy.services.";
const TOOL_CATEGORIES: &[ToolCategory] = &[ToolCategory::WebBrowsing];

/// Direct HTTP/HTTPS request tool with DNS pinning and configurable domain confinement.
pub struct HttpRequestTool {
    domain_allowlist: Vec<String>,
    response_byte_cap: usize,
    request_timeout_secs: Option<u64>,
}

impl HttpRequestTool {
    /// Construct an `HttpRequestTool` normalizing `allowed_domains` and clamping `max_response_size` to `>= 1`.
    #[must_use]
    pub fn new(
        _security: Arc<SecurityPolicy>,
        allowed_domains: Vec<String>,
        max_response_size: usize,
        timeout_secs: impl Into<Option<u64>>,
    ) -> Self {
        Self {
            domain_allowlist: crate::tools::web_fetch::normalize_allowed_domains(allowed_domains),
            response_byte_cap: max_response_size.max(1),
            request_timeout_secs: timeout_secs.into().map(|secs| secs.max(1)),
        }
    }

    pub(super) fn check_target_url(&self, raw_url: &str) -> anyhow::Result<String> {
        let candidate = raw_url.trim();
        if candidate.is_empty() {
            anyhow::bail!("URL cannot be empty");
        }
        if candidate.chars().any(char::is_whitespace) {
            anyhow::bail!("URL cannot contain whitespace");
        }
        if !candidate.starts_with("http://") && !candidate.starts_with("https://") {
            anyhow::bail!("Only http:// and https:// URLs are allowed");
        }

        let host = extract_host(candidate)?;
        if call_is_full() {
            if is_unroutable_host(&host) {
                anyhow::bail!("Blocked unroutable host: {host}");
            }
            return Ok(candidate.to_owned());
        }

        if host.parse::<Ipv6Addr>().is_ok() {
            anyhow::bail!("IPv6 hosts are not supported in http_request");
        }
        if is_private_or_local_host(&host) {
            anyhow::bail!("Blocked local/private host: {host}");
        }
        if !self.domain_allowlist.is_empty()
            && !crate::tools::web_fetch::host_matches_allowlist(&host, &self.domain_allowlist)
        {
            anyhow::bail!("Host '{host}' is not in browser.allowed_domains");
        }

        Ok(candidate.to_owned())
    }

    pub(super) fn build_client_for_target(
        &self,
        target: &PinnedTarget,
        proxy: &ProxyConfig,
    ) -> reqwest::Result<reqwest::Client> {
        build_pinned_http_client(target, proxy, self.request_timeout_secs)
    }

    pub(super) async fn send_pinned_request(
        &self,
        url: &str,
        method: reqwest::Method,
        headers: Vec<(String, String)>,
        body: Option<&str>,
    ) -> anyhow::Result<reqwest::Response> {
        let pinned_target = resolve_pinned_target(url, call_is_full()).await?;
        let active_proxy = crate::config::runtime_proxy_config();
        let client = self.build_client_for_target(&pinned_target, &active_proxy)?;

        let mut req = client.request(method, url);
        for (header_name, header_val) in headers {
            req = req.header(&header_name, &header_val);
        }
        if let Some(payload) = body {
            req = req.body(payload.to_owned());
        }

        Ok(req.send().await?)
    }
}

const fn error_result(reason: String) -> ToolResult {
    ToolResult {
        success: false,
        output: String::new(),
        error: Some(reason),
    }
}

#[async_trait]
impl Tool for HttpRequestTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn description(&self) -> &str {
        TOOL_DESCRIPTION
    }

    fn parameters_schema(&self) -> Value {
        parameters_contract()
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let raw_url = args
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("Missing 'url' parameter"))?;
        let raw_method = args.get("method").and_then(Value::as_str).unwrap_or("GET");
        let raw_headers = args.get("headers").cloned().unwrap_or_else(|| json!({}));
        let request_body = args.get("body").and_then(Value::as_str);

        let checked_url = match self.check_target_url(raw_url) {
            Ok(valid) => valid,
            Err(err) => return Ok(error_result(err.to_string())),
        };
        let verb = match parse_http_verb(raw_method) {
            Ok(parsed) => parsed,
            Err(err) => return Ok(error_result(err.to_string())),
        };
        let header_pairs = extract_header_pairs(&raw_headers);

        match self
            .send_pinned_request(&checked_url, verb, header_pairs, request_body)
            .await
        {
            Ok(resp) => {
                let status = resp.status();
                let code = status.as_u16();
                let reason_phrase = status.canonical_reason().unwrap_or("Unknown");
                let formatted_headers = summarize_response_headers(resp.headers());
                let body_text = match read_capped_body(resp, self.response_byte_cap).await {
                    Ok(content) => content,
                    Err(err) => format!("[Failed to read response body: {err}]"),
                };

                let rendered = format!(
                    "Status: {code} {reason_phrase}\nResponse Headers: {formatted_headers}\n\nResponse Body:\n{body_text}"
                );
                let http_err = (status.is_client_error() || status.is_server_error()).then(|| format!("HTTP {code}"));

                Ok(ToolResult {
                    success: status.is_success(),
                    output: rendered,
                    error: http_err,
                })
            }
            Err(err) => Ok(error_result(format!("HTTP request failed: {err}"))),
        }
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Standard
    }

    fn categories(&self) -> &'static [ToolCategory] {
        TOOL_CATEGORIES
    }
}
