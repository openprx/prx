//! ngrok HTTP ingress tunnel backend.

use super::{ManagedChildSlot, await_url_from_stream, extract_prefixed_url, reap_child};
use async_trait::async_trait as prx_async_trait;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const BACKEND_LABEL: &str = "ngrok";

/// Environment variable consumed by the `ngrok` CLI for authentication so the
/// secret never enters process argument listings.
const AUTH_ENV_VARIABLE: &str = "NGROK_AUTHTOKEN";

/// Maximum wait window for `ngrok` to publish an HTTPS forwarding line on stdout.
const STARTUP_WAIT_BUDGET: Duration = Duration::from_secs(15);

/// Adapter managing an `ngrok http` child process.
pub struct NgrokAdapter(String, Option<String>, ManagedChildSlot);

impl NgrokAdapter {
    /// Construct an `ngrok` tunnel adapter with an authentication token and optional domain.
    pub fn new(credential: String, reserved_domain: Option<String>) -> Self {
        Self(credential, reserved_domain, ManagedChildSlot::empty())
    }

    const fn supervisor(&self) -> &ManagedChildSlot {
        &self.2
    }

    fn prepare_command(&self, bind_port: u16) -> Command {
        let port_text = bind_port.to_string();
        let mut cmd = Command::new("ngrok");
        cmd.args(["http", &port_text]);
        if let Some(host_domain) = self.1.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
            cmd.args(["--domain", host_domain]);
        }
        cmd.args(["--log", "stdout", "--log-format", "logfmt"])
            .env(AUTH_ENV_VARIABLE, &self.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }
}

fn parse_logfmt_https_url(line: &str) -> Option<String> {
    let marker = "url=https://";
    let pos = line.find(marker)?;
    let url_slice = line.get(pos + "url=".len()..)?;
    extract_prefixed_url(url_slice, "https://")
}

#[prx_async_trait]
impl crate::tunnel::Tunnel for NgrokAdapter {
    fn name(&self) -> &'_ str {
        BACKEND_LABEL
    }

    async fn start(&self, _bind_host: &str, bind_port: u16) -> anyhow::Result<String> {
        let mut proc_handle = self.prepare_command(bind_port).spawn()?;
        let Some(out_pipe) = proc_handle.stdout.take() else {
            reap_child(proc_handle).await;
            anyhow::bail!("ngrok subprocess spawned without a captured stdout pipe");
        };

        let discovered = await_url_from_stream(out_pipe, "ngrok", STARTUP_WAIT_BUDGET, parse_logfmt_https_url).await;

        match discovered {
            Ok(Some(endpoint)) => {
                self.supervisor().install(proc_handle, endpoint.clone()).await;
                Ok(endpoint)
            }
            Ok(None) => {
                reap_child(proc_handle).await;
                anyhow::bail!("ngrok did not emit an url=https:// logfmt entry within 15s");
            }
            Err(stream_err) => {
                reap_child(proc_handle).await;
                Err(stream_err)
            }
        }
    }

    async fn stop(&self) -> anyhow::Result<()> {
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
    use super::parse_logfmt_https_url;
    use crate::tunnel::{NgrokTunnel, Tunnel};
    use core::prelude::v1::test as unit_test;
    use std::ffi::OsStr;
    use tokio::test as async_test;

    #[unit_test]
    fn command_keeps_authtoken_in_env_and_honors_optional_domain() {
        let secret = "fixture-ngrok-token-value";
        let with_domain = NgrokTunnel::new(secret.to_owned(), Some("prx.ngrok.app".to_owned()));
        let built = with_domain.prepare_command(8181);
        let raw = built.as_std();

        let argv: Vec<String> = raw.get_args().map(|item| item.to_string_lossy().into_owned()).collect();
        assert!(
            argv.iter().all(|item| !item.contains(secret)),
            "authtoken must never be exposed in process arguments: {argv:?}"
        );
        assert_eq!(
            argv,
            [
                "http",
                "8181",
                "--domain",
                "prx.ngrok.app",
                "--log",
                "stdout",
                "--log-format",
                "logfmt"
            ]
        );

        let env_token = raw
            .get_envs()
            .find(|(k, _)| *k == OsStr::new("NGROK_AUTHTOKEN"))
            .and_then(|(_, v)| v);
        assert_eq!(env_token, Some(OsStr::new(secret)));

        let without_domain = NgrokTunnel::new(secret.to_owned(), None);
        let plain_cmd = without_domain.prepare_command(4000);
        let plain_argv: Vec<String> = plain_cmd
            .as_std()
            .get_args()
            .map(|item| item.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            plain_argv,
            ["http", "4000", "--log", "stdout", "--log-format", "logfmt"]
        );
    }

    #[unit_test]
    fn logfmt_parser_extracts_forwarding_endpoint() {
        let sample = "t=2026-12-10T00:00:00+0000 lvl=info msg=\"started tunnel\" url=https://demo.ngrok-free.app addr=http://localhost:8080";
        assert_eq!(
            parse_logfmt_https_url(sample).as_deref(),
            Some("https://demo.ngrok-free.app")
        );
        assert!(parse_logfmt_https_url("lvl=info msg=starting").is_none());
    }

    #[async_test]
    async fn unstarted_ngrok_adapter_reports_stopped() {
        let adapter = NgrokTunnel::new("fixture-token".to_owned(), None);
        assert_eq!(adapter.name(), "ngrok");
        assert!(adapter.public_url().is_none());
        assert!(!adapter.health_check().await);
        adapter
            .stop()
            .await
            .expect("test: stopping idle ngrok adapter succeeds");
    }
}
