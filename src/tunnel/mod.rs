//! External ingress tunnel abstractions and child-process lifecycle supervisor.

pub(crate) mod cloudflare;
pub(crate) mod custom;
pub(crate) mod ngrok;
pub(crate) mod none;
pub(crate) mod tailscale;

pub use self::cloudflare::CloudflaredAdapter as CloudflareTunnel;
pub use self::custom::CustomCommandAdapter as CustomTunnel;
pub use self::ngrok::NgrokAdapter as NgrokTunnel;
pub use self::none::LocalPassthrough as NoneTunnel;
pub use self::tailscale::TailscaleAdapter as TailscaleTunnel;

use crate::config::schema::TunnelConfig;
use async_trait::async_trait as prx_async_trait;
use parking_lot::RwLock;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Child;
use tokio::sync::Mutex;
use tokio::time::Instant;

/// Common lifecycle interface implemented by every gateway ingress tunnel backend.
#[prx_async_trait]
pub trait Tunnel: Sync + Send {
    /// Backend identifier reported in diagnostics and startup banners.
    fn name(&self) -> &'_ str;

    /// Expose `bind_host:bind_port` through the backend and return the reachable endpoint URL.
    async fn start(&self, bind_host: &str, bind_port: u16) -> anyhow::Result<String>;

    /// Tear down any active tunnel process or session state.
    async fn stop(&self) -> anyhow::Result<()>;

    /// Probe whether the active tunnel backend remains operational.
    async fn health_check(&self) -> core::primitive::bool;

    /// Read the currently published external URL when the tunnel has started.
    fn public_url(&self) -> core::option::Option<String>;
}

/// Supervised child-process container shared by CLI-backed tunnel adapters.
pub(crate) struct ManagedChildSlot {
    process: Mutex<Option<Child>>,
    active_endpoint: RwLock<Option<String>>,
}

impl ManagedChildSlot {
    pub(crate) fn empty() -> Self {
        Self {
            process: Mutex::new(None),
            active_endpoint: RwLock::new(None),
        }
    }

    /// Install a newly spawned child process and publish its external URL,
    /// terminating any stale child that occupied the slot previously.
    pub(crate) async fn install(&self, next_child: Child, endpoint: String) {
        let stale = {
            let mut slot = self.process.lock().await;
            slot.replace(next_child)
        };
        if let Some(previous) = stale {
            reap_child(previous).await;
        }
        *self.active_endpoint.write() = Some(endpoint);
    }

    /// Stop and reap the supervised child process if one is present.
    pub(crate) async fn shutdown(&self) -> anyhow::Result<()> {
        *self.active_endpoint.write() = None;
        let running = {
            let mut slot = self.process.lock().await;
            slot.take()
        };
        if let Some(child) = running {
            reap_child(child).await;
        }
        Ok(())
    }

    /// Check with the operating system whether the supervised process is still alive.
    pub(crate) async fn is_running(&self) -> bool {
        let mut slot = self.process.lock().await;
        let Some(child) = slot.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) => {
                *slot = None;
                *self.active_endpoint.write() = None;
                false
            }
            Err(err) => {
                tracing::warn!("failed polling tunnel child process status: {err}");
                false
            }
        }
    }

    /// Snapshot the published URL without contending on the async process lock.
    pub(crate) fn published_url(&self) -> Option<String> {
        self.active_endpoint.read().clone()
    }
}

/// Terminate a spawned child process and wait briefly for OS reap completion.
pub(crate) async fn reap_child(mut child: Child) {
    if let Err(err) = child.kill().await {
        tracing::debug!("tunnel child kill signal returned: {err}");
    }
    if tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .is_err()
    {
        tracing::warn!("timed out waiting for tunnel child process reap");
    }
}

/// Extract the first whitespace-delimited URL starting with `scheme_prefix` from `line`.
pub(crate) fn extract_prefixed_url(line: &str, scheme_prefix: &str) -> Option<String> {
    let offset = line.find(scheme_prefix)?;
    let tail = line.get(offset..)?;
    let token = tail.split_whitespace().next()?;
    (!token.is_empty()).then(|| token.to_owned())
}

/// Read lines from `stream` until `deadline_window` elapses, returning the first URL
/// matched by `matcher`.
pub(crate) async fn await_url_from_stream<R, F>(
    stream: R,
    label: &str,
    deadline_window: Duration,
    mut matcher: F,
) -> anyhow::Result<Option<String>>
where
    R: AsyncRead + Unpin,
    F: FnMut(&str) -> Option<String>,
{
    let mut lines = BufReader::new(stream).lines();
    let cutoff = Instant::now() + deadline_window;

    loop {
        let now = Instant::now();
        if now >= cutoff {
            return Ok(None);
        }
        let remaining = cutoff.saturating_duration_since(now);
        let step_budget = remaining.min(Duration::from_secs(4));

        match tokio::time::timeout(step_budget, lines.next_line()).await {
            Ok(Ok(Some(text))) => {
                tracing::debug!(backend = label, "tunnel output line received");
                if let Some(found) = matcher(&text) {
                    return Ok(Some(found));
                }
            }
            Ok(Ok(None)) => return Ok(None),
            Ok(Err(io_err)) => {
                anyhow::bail!("failed reading {label} output stream: {io_err}");
            }
            Err(_elapsed) => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectedProvider {
    Disabled,
    Cloudflare,
    Tailscale,
    Ngrok,
    Custom,
}

impl SelectedProvider {
    fn from_raw(raw: &str) -> anyhow::Result<Self> {
        const KNOWN: &[(&str, SelectedProvider)] = &[
            ("", SelectedProvider::Disabled),
            ("none", SelectedProvider::Disabled),
            ("cloudflare", SelectedProvider::Cloudflare),
            ("tailscale", SelectedProvider::Tailscale),
            ("ngrok", SelectedProvider::Ngrok),
            ("custom", SelectedProvider::Custom),
        ];
        let key = raw.trim();
        KNOWN
            .iter()
            .find_map(|(label, variant)| (*label == key).then_some(*variant))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "unsupported tunnel.provider \"{key}\"; expected one of: none, cloudflare, tailscale, ngrok, custom"
                )
            })
    }
}

/// Construct the configured tunnel implementation, or `Ok(None)` when external
/// ingress exposure is disabled.
pub fn create_tunnel(tunnel_cfg: &TunnelConfig) -> anyhow::Result<Option<Box<dyn Tunnel>>> {
    match SelectedProvider::from_raw(&tunnel_cfg.provider)? {
        SelectedProvider::Disabled => Ok(None),
        SelectedProvider::Cloudflare => {
            let section = tunnel_cfg.cloudflare.as_ref().ok_or_else(|| {
                anyhow::anyhow!(
                    "tunnel.provider is set to \"cloudflare\", so a [tunnel.cloudflare] configuration block is required"
                )
            })?;
            let adapter = CloudflareTunnel::new(section.token.clone());
            Ok(Some(Box::new(adapter)))
        }
        SelectedProvider::Tailscale => {
            let (use_funnel, custom_host) = tunnel_cfg
                .tailscale
                .as_ref()
                .map_or((false, None), |section| (section.funnel, section.hostname.clone()));
            let adapter = TailscaleTunnel::new(use_funnel, custom_host);
            Ok(Some(Box::new(adapter)))
        }
        SelectedProvider::Ngrok => {
            let section = tunnel_cfg.ngrok.as_ref().ok_or_else(|| {
                anyhow::anyhow!(
                    "tunnel.provider is set to \"ngrok\", so a [tunnel.ngrok] configuration block is required"
                )
            })?;
            let adapter = NgrokTunnel::new(section.auth_token.clone(), section.domain.clone());
            Ok(Some(Box::new(adapter)))
        }
        SelectedProvider::Custom => {
            let section = tunnel_cfg.custom.as_ref().ok_or_else(|| {
                anyhow::anyhow!(
                    "tunnel.provider is set to \"custom\", so a [tunnel.custom] configuration block is required"
                )
            })?;
            let adapter = CustomTunnel::new(
                section.start_command.clone(),
                section.health_url.clone(),
                section.url_pattern.clone(),
            );
            Ok(Some(Box::new(adapter)))
        }
    }
}

#[cfg(all(test, not(doctest)))]
mod tests {
    use super::*;
    use crate::config::schema::{CloudflareTunnelConfig, CustomTunnelConfig, NgrokTunnelConfig, TailscaleTunnelConfig};
    use core::prelude::v1::test as unit_test;
    use std::process::Stdio;
    use tokio::process::Command;
    use tokio::test as async_test;

    fn cfg_for_provider(provider_label: &str) -> TunnelConfig {
        let mut cfg = TunnelConfig::default();
        cfg.provider = provider_label.to_owned();
        cfg
    }

    #[unit_test]
    fn dispatch_returns_none_for_disabled_providers() {
        let default_cfg = TunnelConfig::default();
        assert!(
            create_tunnel(&default_cfg)
                .expect("test: default tunnel config succeeds")
                .is_none(),
            "default provider 'none' must yield Ok(None)"
        );

        let blank_cfg = cfg_for_provider("");
        assert!(
            create_tunnel(&blank_cfg)
                .expect("test: empty provider succeeds")
                .is_none(),
            "blank provider string must yield Ok(None)"
        );
    }

    #[unit_test]
    fn dispatch_rejects_unrecognized_provider_name() {
        let invalid_cfg = cfg_for_provider("stunnel");
        let err = match create_tunnel(&invalid_cfg) {
            Ok(_) => panic!("test: unrecognized provider should return Err"),
            Err(err) => err.to_string(),
        };
        assert!(
            err.contains("stunnel"),
            "error message should mention the rejected provider name: {err}"
        );
    }

    #[unit_test]
    fn dispatch_requires_provider_subsections_when_selected() {
        for (provider_key, expected_marker) in [
            ("cloudflare", "[tunnel.cloudflare]"),
            ("ngrok", "[tunnel.ngrok]"),
            ("custom", "[tunnel.custom]"),
        ] {
            let cfg = cfg_for_provider(provider_key);
            let err = match create_tunnel(&cfg) {
                Ok(_) => panic!("test: missing subsection for {provider_key} must fail"),
                Err(err) => err.to_string(),
            };
            assert!(
                err.contains(expected_marker),
                "missing subsection error for {provider_key} should mention {expected_marker}: {err}"
            );
        }
    }

    #[unit_test]
    fn dispatch_builds_each_configured_adapter() {
        let mut cf_cfg = cfg_for_provider("cloudflare");
        cf_cfg.cloudflare = Some(CloudflareTunnelConfig {
            token: "fixture-cf-credential".to_owned(),
        });
        let cf = create_tunnel(&cf_cfg)
            .expect("test: cloudflare config valid")
            .expect("test: cloudflare adapter present");
        assert_eq!(cf.name(), "cloudflare");
        assert!(cf.public_url().is_none());

        let ts_default_cfg = cfg_for_provider("tailscale");
        let ts = create_tunnel(&ts_default_cfg)
            .expect("test: tailscale without subsection uses defaults")
            .expect("test: tailscale adapter present");
        assert_eq!(ts.name(), "tailscale");

        let mut ts_explicit_cfg = cfg_for_provider("tailscale");
        ts_explicit_cfg.tailscale = Some(TailscaleTunnelConfig {
            funnel: true,
            hostname: Some("prx-node.ts.net".to_owned()),
        });
        let ts_funnel = create_tunnel(&ts_explicit_cfg)
            .expect("test: explicit tailscale config valid")
            .expect("test: tailscale funnel adapter present");
        assert_eq!(ts_funnel.name(), "tailscale");

        let mut ng_cfg = cfg_for_provider("ngrok");
        ng_cfg.ngrok = Some(NgrokTunnelConfig {
            auth_token: "fixture-ng-credential".to_owned(),
            domain: Some("edge.example.com".to_owned()),
        });
        let ng = create_tunnel(&ng_cfg)
            .expect("test: ngrok config valid")
            .expect("test: ngrok adapter present");
        assert_eq!(ng.name(), "ngrok");

        let mut cu_cfg = cfg_for_provider("custom");
        cu_cfg.custom = Some(CustomTunnelConfig {
            start_command: "echo ready".to_owned(),
            health_url: Some("http://127.0.0.1:9/health".to_owned()),
            url_pattern: Some("ready".to_owned()),
        });
        let cu = create_tunnel(&cu_cfg)
            .expect("test: custom config valid")
            .expect("test: custom adapter present");
        assert_eq!(cu.name(), "custom");
    }

    #[async_test]
    async fn supervisor_slot_tracks_lifecycle_and_reaps_process() {
        let slot = ManagedChildSlot::empty();
        assert!(!slot.is_running().await, "empty slot must not report running");
        assert!(slot.published_url().is_none(), "empty slot has no URL");
        slot.shutdown().await.expect("test: shutting down empty slot succeeds");

        let mut sleep_cmd = Command::new("sleep");
        sleep_cmd
            .arg("20")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let sleeper = sleep_cmd.spawn().expect("test: spawn sleep fixture");

        slot.install(sleeper, "https://prx-tunnel.example.com".to_owned()).await;
        assert!(slot.is_running().await, "installed sleep child should be running");
        assert_eq!(
            slot.published_url().as_deref(),
            Some("https://prx-tunnel.example.com"),
            "installed endpoint URL must be readable"
        );

        slot.shutdown().await.expect("test: shutdown terminates child");
        assert!(!slot.is_running().await, "slot must report stopped after shutdown");
        assert!(slot.published_url().is_none(), "endpoint URL must clear on shutdown");
    }

    #[unit_test]
    fn url_extractor_handles_embedded_tokens() {
        assert_eq!(
            extract_prefixed_url("INF Visit https://edge.example.com/path now", "https://").as_deref(),
            Some("https://edge.example.com/path")
        );
        assert!(extract_prefixed_url("no url present here", "https://").is_none());
    }
}
