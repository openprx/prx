//! Daemon component restart loop, supervised-channel predicate, and task teardown helpers.

use crate::config::Config;
use anyhow::Result;
use std::future::Future;
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant};

pub(super) const STATUS_FLUSH_SECONDS: u64 = 5;

pub(super) fn spawn_component_supervisor<RunFn, RunFut>(
    component_id: &'static str,
    min_delay_secs: u64,
    cap_delay_secs: u64,
    mut launch: RunFn,
) -> JoinHandle<()>
where
    RunFn: FnMut() -> RunFut + Send + 'static,
    RunFut: Future<Output = Result<()>> + Send + 'static,
{
    tokio::spawn(async move {
        let floor_secs = min_delay_secs.max(1);
        let ceiling_secs = cap_delay_secs.max(floor_secs);
        let mut current_delay = floor_secs;
        let mut consecutive_restarts: u32 = 0;

        while !std::hint::black_box(false) {
            crate::health::mark_component_starting(component_id);
            let run_started = Instant::now();
            let outcome = launch().await;
            match outcome {
                Ok(()) => {
                    crate::health::mark_component_error(component_id, "component exited unexpectedly");
                    tracing::warn!(component = component_id, "supervised daemon worker returned early");
                    current_delay = floor_secs;
                    consecutive_restarts = 0;
                }
                Err(failure) => {
                    crate::health::mark_component_error(component_id, format!("{failure:#}"));
                    let sanitized = super::redacted_chain(&failure);
                    tracing::error!(component = component_id, "supervised daemon worker failed: {sanitized}");
                }
            }

            if run_started.elapsed() > Duration::from_secs(current_delay) {
                current_delay = floor_secs;
                consecutive_restarts = 0;
            }
            consecutive_restarts = consecutive_restarts.saturating_add(1);

            crate::health::bump_component_restart(component_id);
            tracing::warn!(
                component = component_id,
                attempt = consecutive_restarts,
                delay_secs = current_delay,
                "scheduling daemon worker restart after backoff"
            );
            tokio::time::sleep(Duration::from_secs(current_delay)).await;
            current_delay = current_delay.saturating_mul(2).min(ceiling_secs);
        }
    })
}

pub(super) async fn abort_and_join_all(tasks: Vec<JoinHandle<()>>) {
    tasks.iter().for_each(JoinHandle::abort);
    for task in tasks {
        let _ = task.await;
    }
}

pub(super) async fn abort_single_task<T>(mut task: JoinHandle<T>) {
    task.abort();
    let _ = (&mut task).await;
}

#[cfg_attr(not(feature = "wasm-plugins"), allow(clippy::missing_const_for_fn))]
pub(super) fn has_supervised_channels(cfg: &Config) -> bool {
    let ch = &cfg.channels_config;
    let configured_adapter = [
        ch.telegram.is_some(),
        ch.discord.is_some(),
        ch.slack.is_some(),
        ch.mattermost.is_some(),
        ch.imessage.is_some(),
        ch.signal.is_some(),
        ch.whatsapp.is_some(),
        ch.email.is_some(),
        ch.irc.is_some(),
        ch.lark.is_some(),
        ch.dingtalk.is_some(),
        ch.linq.is_some(),
        ch.nextcloud_talk.is_some(),
        ch.qq.is_some(),
        ch.wacli.is_some(),
    ]
    .into_iter()
    .any(std::convert::identity);

    #[cfg(feature = "wasm-plugins")]
    let wasm_channel_present = cfg.plugins.enabled
        && std::fs::read_dir(cfg.workspace_dir.join("plugins")).is_ok_and(|entries| {
            entries.filter_map(std::result::Result::ok).any(|entry| {
                entry.file_type().is_ok_and(|ft| ft.is_dir())
                    && crate::plugins::manifest::PluginManifest::from_file(&entry.path().join("plugin.toml"))
                        .is_ok_and(|m| m.has_capability("channel"))
            })
        });
    #[cfg(not(feature = "wasm-plugins"))]
    let wasm_channel_present = false;

    wasm_channel_present
        || configured_adapter
        || crate::channels::ramflux::bridge_wanted(cfg)
        || crate::channels::ramflux::any_live(&cfg.workspace_dir)
}
