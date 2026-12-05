//! In-process Cron scheduler hosted by `prx chat` when no `prx daemon` is active.

use crate::config::Config;
use crate::cron::due_jobs;
use chrono::Utc;
use std::time::Duration;
use tokio::task::{AbortHandle, JoinHandle};
use tokio_util::sync::CancellationToken;

const INITIAL_POLL_DELAY: Duration = Duration::from_secs(2);
const MIN_POLL_SECONDS: u64 = 5;
const CHAT_CRON_COMPONENT: &str = "cron-chat";

/// Background Cron scheduler running inside a `prx chat` process.
///
/// Mirrors [`crate::XinChatHost`]: starts when `config.cron.enabled` is `true`,
/// yields every poll cycle while a live `prx daemon` serves the workspace, and
/// dispatches due cron jobs locally when no daemon is running.
pub struct CronChatHost {
    shutdown: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl CronChatHost {
    /// Start the in-process Cron host for `config`, or `None` when in-process
    /// scheduling is disabled (`!config.xin.in_process_scheduler` or `config.scheduler.max_tasks == 0`).
    #[must_use]
    pub fn start(config: &Config) -> Option<Self> {
        if !config.xin.in_process_scheduler || config.scheduler.max_tasks == 0 {
            return None;
        }
        let shutdown = CancellationToken::new();
        let loop_shutdown = shutdown.clone();
        let owned_config = config.clone();
        let task = tokio::spawn(async move {
            run_chat_cron_loop(owned_config, loop_shutdown).await;
        });
        Some(Self {
            shutdown,
            task: Some(task),
        })
    }

    /// Cancel polling, abort any still-running jobs started by this host, and
    /// wait for the host loop task to exit.
    pub async fn stop(mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.task.take()
            && let Err(error) = task.await
        {
            tracing::warn!(target: "cron", "in-process chat cron host ended abnormally: {error}");
        }
    }
}

impl Drop for CronChatHost {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn run_chat_cron_loop(config: Config, shutdown: CancellationToken) {
    let poll_secs = config.reliability.scheduler_poll_secs.max(MIN_POLL_SECONDS);
    let security = crate::runtime::bootstrap::build_security_policy(&config);
    let worker_id = format!("cron-chat-{}", uuid::Uuid::new_v4());
    let mut active_aborts: Vec<AbortHandle> = Vec::new();

    tokio::select! {
        biased;
        () = shutdown.cancelled() => return,
        () = tokio::time::sleep(INITIAL_POLL_DELAY) => {}
    }

    loop {
        active_aborts.retain(|handle| !handle.is_finished());
        if !crate::xin::store::live_daemon(&config, &worker_id).unwrap_or(false) {
            match due_jobs(&config, Utc::now()) {
                Ok(jobs) if !jobs.is_empty() => {
                    let started =
                        super::scheduler::spawn_due_jobs(&config, &security, jobs, CHAT_CRON_COMPONENT, &worker_id);
                    active_aborts.extend(started.iter().map(JoinHandle::abort_handle));
                    tokio::spawn(super::scheduler::report_job_outcomes(started));
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(target: "cron", "in-process chat cron query failed: {error}");
                }
            }
        }

        tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            () = tokio::time::sleep(Duration::from_secs(poll_secs)) => {}
        }
    }

    for handle in active_aborts {
        if !handle.is_finished() {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cron::{
        CronJobLineage, JobCreator, JobOrigin, Schedule, add_shell_job_with_lineage_and_approval_grant, list_runs,
    };
    use tempfile::TempDir;

    fn test_config(workspace: &std::path::Path) -> Config {
        let mut config = Config::default();
        config.workspace_dir = workspace.to_path_buf();
        config.config_path = workspace.join("config.toml");
        config.xin.in_process_scheduler = true;
        config.reliability.scheduler_poll_secs = 5;
        config
    }

    #[test]
    fn start_returns_none_when_in_process_scheduler_disabled() {
        let dir = TempDir::new().expect("test: tempdir");
        let mut config = test_config(dir.path());
        config.xin.in_process_scheduler = false;
        assert!(CronChatHost::start(&config).is_none());
    }

    #[tokio::test]
    async fn start_executes_due_shell_job_when_no_daemon_active_and_stops_cleanly() {
        let dir = TempDir::new().expect("test: tempdir");
        std::fs::create_dir_all(dir.path()).expect("test: create workspace");
        let config = test_config(dir.path());
        let marker_path = dir.path().join("cron-chat-marker.txt");

        let lineage = CronJobLineage {
            origin: JobOrigin::LocalOperator,
            created_via: JobCreator::OperatorCli,
            ..CronJobLineage::default()
        };
        let job = add_shell_job_with_lineage_and_approval_grant(
            &config,
            Some("chat-host-probe".to_string()),
            Schedule::Every { every_ms: 10 },
            "printf 'hosted-ok' > cron-chat-marker.txt",
            None,
            lineage,
        )
        .expect("test: add shell cron job");

        let host = CronChatHost::start(&config).expect("test: start CronChatHost");

        let wait_result = tokio::time::timeout(Duration::from_secs(6), async {
            loop {
                if marker_path.exists() {
                    let runs = list_runs(&config, &job.id, 5).unwrap_or_default();
                    if !runs.is_empty() {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        host.stop().await;

        assert!(
            wait_result.is_ok(),
            "due shell job must execute within initial poll window"
        );
        let bytes = std::fs::read(&marker_path).expect("test: read marker file");
        assert_eq!(bytes, b"hosted-ok");
    }

    #[tokio::test]
    async fn skips_due_jobs_while_live_daemon_heartbeat_present() {
        let dir = TempDir::new().expect("test: tempdir");
        let config = test_config(dir.path());
        crate::xin::store::upsert_worker(&config, "daemon-test-1", crate::xin::store::WorkerKind::Daemon)
            .expect("test: register live daemon heartbeat");

        let lineage = CronJobLineage {
            origin: JobOrigin::LocalOperator,
            created_via: JobCreator::OperatorCli,
            ..CronJobLineage::default()
        };
        let job = add_shell_job_with_lineage_and_approval_grant(
            &config,
            Some("daemon-guarded".to_string()),
            Schedule::Every { every_ms: 10 },
            "printf 'should-not-run' > guarded.txt",
            None,
            lineage,
        )
        .expect("test: add guarded shell job");

        let host = CronChatHost::start(&config).expect("test: start CronChatHost");
        tokio::time::sleep(Duration::from_millis(2_400)).await;
        host.stop().await;

        assert!(
            !dir.path().join("guarded.txt").exists(),
            "CronChatHost must yield to a live daemon worker"
        );
        let runs = list_runs(&config, &job.id, 5).expect("test: list runs");
        assert!(
            runs.is_empty(),
            "no runs should be recorded by CronChatHost while daemon is live"
        );
    }
}
