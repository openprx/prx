//! Cloudflare Zero Trust (`cloudflared`) ingress tunnel backend.

use super::{ManagedChildSlot, await_url_from_stream, extract_prefixed_url, reap_child};
use async_trait::async_trait as prx_async_trait;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

const BACKEND_LABEL: &str = "cloudflare";

/// Environment key through which `cloudflared` consumes its connector credential,
/// keeping secrets out of process argument tables (`ps` / `/proc/<pid>/cmdline`).
const CONNECTOR_TOKEN_ENV_KEY: &str = "TUNNEL_TOKEN";

/// Startup window allowed for `cloudflared` to emit its assigned HTTPS endpoint.
const STARTUP_WAIT_BUDGET: Duration = Duration::from_secs(30);

/// Adapter managing a `cloudflared tunnel` subprocess.
pub struct CloudflaredAdapter(String, ManagedChildSlot);

impl CloudflaredAdapter {
    /// Create a new Cloudflare tunnel adapter holding the connector token in memory.
    pub fn new(connector_token: String) -> Self {
        Self(connector_token, ManagedChildSlot::empty())
    }

    fn connector_token(&self) -> &str {
        &self.0
    }

    const fn supervisor(&self) -> &ManagedChildSlot {
        &self.1
    }

    fn prepare_command(&self, bind_port: u16) -> Command {
        let local_target = format!("http://localhost:{bind_port}");
        let mut cmd = Command::new("cloudflared");
        cmd.args(["tunnel", "--no-autoupdate", "run", "--url", &local_target])
            .env(CONNECTOR_TOKEN_ENV_KEY, self.connector_token())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }
}

#[prx_async_trait]
impl crate::tunnel::Tunnel for CloudflaredAdapter {
    fn name(&self) -> &'_ str {
        BACKEND_LABEL
    }

    async fn start(&self, _bind_host: &str, bind_port: u16) -> anyhow::Result<String> {
        let mut proc_handle = self.prepare_command(bind_port).spawn()?;
        let Some(err_pipe) = proc_handle.stderr.take() else {
            reap_child(proc_handle).await;
            anyhow::bail!("cloudflared subprocess spawned without a captured stderr pipe");
        };

        let discovered = await_url_from_stream(err_pipe, "cloudflared", STARTUP_WAIT_BUDGET, |line| {
            extract_prefixed_url(line, "https://")
        })
        .await;

        match discovered {
            Ok(Some(endpoint)) => {
                self.supervisor().install(proc_handle, endpoint.clone()).await;
                Ok(endpoint)
            }
            Ok(None) => {
                reap_child(proc_handle).await;
                anyhow::bail!("cloudflared did not report an https:// endpoint before the 30s startup budget elapsed");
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
    use crate::tunnel::{CloudflareTunnel, Tunnel};
    use core::prelude::v1::test as unit_test;
    use std::ffi::OsStr;
    use tokio::test as async_test;

    #[unit_test]
    fn invocation_passes_credential_via_env_only() {
        let credential = "fixture-cf-connector-secret";
        let adapter = CloudflareTunnel::new(credential.to_owned());
        let built = adapter.prepare_command(7070);
        let raw = built.as_std();

        let argv: Vec<String> = raw.get_args().map(|item| item.to_string_lossy().into_owned()).collect();
        assert!(
            argv.iter().all(|item| !item.contains(credential)),
            "connector token must never appear in process argv: {argv:?}"
        );
        assert_eq!(
            argv,
            ["tunnel", "--no-autoupdate", "run", "--url", "http://localhost:7070"]
        );

        let env_val = raw
            .get_envs()
            .find(|(k, _)| *k == OsStr::new("TUNNEL_TOKEN"))
            .and_then(|(_, v)| v);
        assert_eq!(
            env_val,
            Some(OsStr::new(credential)),
            "TUNNEL_TOKEN environment variable must carry the connector secret"
        );
    }

    #[async_test]
    async fn unstarted_adapter_reports_inactive_state() {
        let adapter = CloudflareTunnel::new("fixture-token".to_owned());
        assert_eq!(adapter.name(), "cloudflare");
        assert!(adapter.public_url().is_none());
        assert!(!adapter.health_check().await);
        adapter
            .stop()
            .await
            .expect("test: stopping idle cloudflare adapter succeeds");
    }
}
