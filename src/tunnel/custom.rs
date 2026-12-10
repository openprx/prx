//! User-defined external command ingress tunnel backend.

use super::{ManagedChildSlot, await_url_from_stream, extract_prefixed_url};
use async_trait::async_trait as prx_async_trait;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const BACKEND_LABEL: &str = "custom";

/// Maximum startup window when scanning custom tunnel stdout for an announced URL.
const URL_SCAN_WINDOW: Duration = Duration::from_secs(15);

/// HTTP probe timeout when `health_url` is configured on a custom tunnel.
const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Adapter executing an operator-supplied tunnel command template (`{host}` / `{port}`).
pub struct CustomCommandAdapter {
    template: String,
    probe_url: Option<String>,
    url_hint: Option<String>,
    supervisor: ManagedChildSlot,
}

impl CustomCommandAdapter {
    /// Construct a custom tunnel adapter from a command template, optional health probe URL,
    /// and optional stdout URL hint pattern.
    pub fn new(template: String, probe_url: Option<String>, url_hint: Option<String>) -> Self {
        Self {
            template,
            probe_url,
            url_hint,
            supervisor: ManagedChildSlot::empty(),
        }
    }

    fn expand_command_tokens(&self, bind_host: &str, bind_port: u16) -> anyhow::Result<(String, Vec<String>)> {
        let rendered = self
            .template
            .replace("{port}", &bind_port.to_string())
            .replace("{host}", bind_host);
        let mut tokens = rendered.split_whitespace();
        let Some(executable) = tokens.next() else {
            anyhow::bail!("custom tunnel start_command must contain an executable name");
        };
        let remaining = tokens.map(str::to_owned).collect();
        Ok((executable.to_owned(), remaining))
    }
}

fn match_custom_stdout_url(line: &str, hint: &str) -> Option<String> {
    if !line.contains(hint) && !line.contains("https://") && !line.contains("http://") {
        return None;
    }
    extract_prefixed_url(line, "https://").or_else(|| extract_prefixed_url(line, "http://"))
}

#[prx_async_trait]
impl crate::tunnel::Tunnel for CustomCommandAdapter {
    fn name(&self) -> &'_ str {
        BACKEND_LABEL
    }

    async fn start(&self, bind_host: &str, bind_port: u16) -> anyhow::Result<String> {
        let (binary, argv) = self.expand_command_tokens(bind_host, bind_port)?;

        let mut cmd = Command::new(&binary);
        cmd.args(&argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut proc_handle = cmd.spawn()?;
        let mut resolved_url = format!("http://{bind_host}:{bind_port}");

        if let Some(hint) = self.url_hint.as_deref() {
            if let Some(out_pipe) = proc_handle.stdout.take() {
                let matcher = |line: &str| match_custom_stdout_url(line, hint);
                let scan = await_url_from_stream(out_pipe, "custom-tunnel", URL_SCAN_WINDOW, matcher);
                match scan.await {
                    Ok(Some(extracted)) => {
                        resolved_url = extracted;
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::debug!("custom tunnel stdout closed during URL discovery: {err}");
                    }
                }
            }
        }

        self.supervisor.install(proc_handle, resolved_url.clone()).await;
        Ok(resolved_url)
    }

    async fn stop(&self) -> anyhow::Result<()> {
        self.supervisor.shutdown().await
    }

    async fn health_check(&self) -> core::primitive::bool {
        if let Some(probe_url) = self.probe_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            let http_client = match crate::config::build_runtime_proxy_client("tunnel.custom") {
                Ok(client) => client,
                Err(err) => {
                    tracing::warn!("falling back to direct HTTP client for custom tunnel health probe: {err}");
                    reqwest::Client::new()
                }
            };
            let request = http_client.get(probe_url).timeout(HEALTH_PROBE_TIMEOUT);
            return request.send().await.is_ok();
        }
        self.supervisor.is_running().await
    }

    fn public_url(&self) -> core::option::Option<String> {
        self.supervisor.published_url()
    }
}

#[cfg(all(test, not(doctest)))]
mod tests {
    use crate::tunnel::{CustomTunnel, Tunnel};
    use tokio::test as async_test;

    #[async_test]
    async fn whitespace_only_command_is_rejected() {
        let adapter = CustomTunnel::new("   \t  ".to_owned(), None, None);
        let outcome = adapter.start("127.0.0.1", 8080).await;
        let err_msg = outcome.expect_err("test: blank command must fail").to_string();
        assert!(
            err_msg.contains("start_command"),
            "error should describe missing start_command executable: {err_msg}"
        );
    }

    #[async_test]
    async fn command_without_url_hint_uses_local_origin() {
        let adapter = CustomTunnel::new("sleep 2".to_owned(), None, None);
        let endpoint = adapter
            .start("127.0.0.1", 5123)
            .await
            .expect("test: sleep command spawns cleanly");
        assert_eq!(endpoint, "http://127.0.0.1:5123");
        assert_eq!(adapter.public_url().as_deref(), Some("http://127.0.0.1:5123"));
        assert!(
            adapter.health_check().await,
            "running sleep child must pass health check"
        );

        adapter.stop().await.expect("test: stop reaps sleep child");
        assert!(adapter.public_url().is_none());
        assert!(!adapter.health_check().await);
    }

    #[async_test]
    async fn command_substitutes_placeholders_and_extracts_stdout_url() {
        let cmd_tpl = "echo forwarding http://{host}:{port} via https://tunnel.example.org/edge".to_owned();
        let adapter = CustomTunnel::new(cmd_tpl, Option::default(), Some("tunnel.example.org".to_owned()));
        let endpoint = adapter
            .start("10.0.0.5", 7777)
            .await
            .expect("test: echo command succeeds");
        assert_eq!(endpoint, "https://tunnel.example.org/edge");
        assert_eq!(adapter.public_url().as_deref(), Some("https://tunnel.example.org/edge"));
        adapter.stop().await.expect("test: stop cleans up slot");
    }

    #[async_test]
    async fn unreachable_liveness_endpoint_reports_unhealthy() {
        let adapter = CustomTunnel::new("sleep 1".to_owned(), Some("http://127.0.0.1:9/live".to_owned()), None);
        assert!(
            !adapter.health_check().await,
            "closed loopback discard port must fail HTTP health probe"
        );
    }
}
