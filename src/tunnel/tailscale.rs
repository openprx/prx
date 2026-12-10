//! Tailscale `serve` / `funnel` ingress tunnel backend.

use super::ManagedChildSlot;
use async_trait::async_trait as prx_async_trait;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const BACKEND_LABEL: &str = "tailscale";

/// Maximum wait time for auxiliary `tailscale status` or `reset` CLI invocations.
const CONTROL_CMD_TIMEOUT: Duration = Duration::from_secs(10);

/// Adapter managing a `tailscale serve` (tailnet) or `tailscale funnel` (public) session.
pub struct TailscaleAdapter(bool, Option<String>, ManagedChildSlot);

impl TailscaleAdapter {
    /// Construct a Tailscale tunnel adapter in `funnel` (public) or `serve` (tailnet) mode.
    pub fn new(funnel_mode: bool, dns_override: Option<String>) -> Self {
        Self(funnel_mode, dns_override, ManagedChildSlot::empty())
    }

    const fn mode_verb(&self) -> &'static str {
        if self.0 { "funnel" } else { "serve" }
    }

    const fn supervisor(&self) -> &ManagedChildSlot {
        &self.2
    }

    async fn resolve_dns_host(&self) -> anyhow::Result<String> {
        if let Some(configured) = self.1.as_deref().map(str::trim).filter(|val| !val.is_empty()) {
            return Ok(configured.trim_end_matches('.').to_owned());
        }

        let mut query = Command::new("tailscale");
        query.args(["status", "--json"]).stdin(Stdio::null()).kill_on_drop(true);

        let completed = tokio::time::timeout(CONTROL_CMD_TIMEOUT, query.output())
            .await
            .map_err(|_| anyhow::anyhow!("tailscale status --json timed out after 10s"))??;

        if !completed.status.success() {
            let detail = String::from_utf8_lossy(&completed.stderr);
            anyhow::bail!("tailscale status query failed: {}", detail.trim());
        }

        Ok(parse_dns_name_from_status(&completed.stdout))
    }
}

fn parse_dns_name_from_status(payload: &[u8]) -> String {
    let parsed: serde_json::Value = match serde_json::from_slice(payload) {
        Ok(doc) => doc,
        Err(err) => {
            tracing::warn!("unable to decode tailscale status JSON, falling back to localhost: {err}");
            return "localhost".to_owned();
        }
    };
    parsed
        .pointer("/Self/DNSName")
        .and_then(serde_json::Value::as_str)
        .map(|raw| raw.trim().trim_end_matches('.'))
        .filter(|trimmed| !trimmed.is_empty())
        .unwrap_or("localhost")
        .to_owned()
}

#[prx_async_trait]
impl crate::tunnel::Tunnel for TailscaleAdapter {
    fn name(&self) -> &'_ str {
        BACKEND_LABEL
    }

    async fn start(&self, _bind_host: &str, bind_port: u16) -> anyhow::Result<String> {
        let dns_host = self.resolve_dns_host().await?;
        let port_arg = bind_port.to_string();

        let mut runner = Command::new("tailscale");
        runner
            .args([self.mode_verb(), &port_arg])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let child_proc = runner.spawn()?;
        let endpoint = format!("https://{dns_host}:{bind_port}");
        self.supervisor().install(child_proc, endpoint.clone()).await;
        Ok(endpoint)
    }

    async fn stop(&self) -> anyhow::Result<()> {
        let mut reset_cmd = Command::new("tailscale");
        reset_cmd
            .args([self.mode_verb(), "reset"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        if let Err(err) = tokio::time::timeout(CONTROL_CMD_TIMEOUT, reset_cmd.output()).await {
            tracing::debug!("tailscale reset command timed out during shutdown: {err}");
        }

        self.supervisor().shutdown().await
    }

    async fn health_check(&self) -> core::primitive::bool {
        self.supervisor().is_running().await
    }

    fn public_url(&self) -> core::option::Option<String> {
        self.supervisor().published_url()
    }
}

#[cfg(all(test, not(doctest)))]
mod tests {
    use super::parse_dns_name_from_status;
    use crate::tunnel::{TailscaleTunnel, Tunnel};
    use core::prelude::v1::test as unit_test;
    use tokio::test as async_test;

    #[unit_test]
    fn mode_selection_and_status_json_extraction() {
        let serve_adapter = TailscaleTunnel::new(false, None);
        assert_eq!(serve_adapter.mode_verb(), "serve");

        let funnel_adapter = TailscaleTunnel::new(true, Some("prx-box.tailnet.ts.net.".to_owned()));
        assert_eq!(funnel_adapter.mode_verb(), "funnel");

        let sample = br#"{"Self":{"DNSName":"prx-node.tail01.ts.net."}}"#;
        assert_eq!(parse_dns_name_from_status(sample), "prx-node.tail01.ts.net");
        assert_eq!(parse_dns_name_from_status(b"{}"), "localhost");
        assert_eq!(parse_dns_name_from_status(b"not-json"), "localhost");
    }

    #[async_test]
    async fn idle_tailscale_adapter_is_inactive() {
        let adapter = TailscaleTunnel::new(false, Some("prx-node.ts.net".to_owned()));
        assert_eq!(adapter.name(), "tailscale");
        assert!(adapter.public_url().is_none());
        assert!(!adapter.health_check().await);
    }
}
