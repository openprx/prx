//! `schedule_run_started` and `schedule_run_finished`: the notification pair
//! of one run of a cron job or Xin task.

use super::event::HookEvent;
use super::identity::HookIdentity;
use super::manager::HookManager;

/// Characters of a run's output the finished event carries.
const OUTPUT_EXCERPT_CHARS: usize = 200;

/// One claimed run of a scheduled job or task. [`Self::start`] queues the
/// started event; [`Self::finish`] queues the finished one. Both are queued
/// and never awaited, and delivery continues after this value is dropped.
pub struct ScheduleRun {
    hooks: HookManager,
    identity: HookIdentity,
    kind: &'static str,
    target_id: std::sync::Arc<str>,
    workspace_id: std::sync::Arc<str>,
    mode: &'static str,
    name: Option<String>,
    started: std::time::Instant,
}

impl ScheduleRun {
    fn schedule_engine(kind: &str) -> crate::observability::awareness::ScheduleEngine {
        use crate::observability::awareness::ScheduleEngine;
        match kind {
            "cron" => ScheduleEngine::Cron,
            "xin" => ScheduleEngine::Xin,
            _ => ScheduleEngine::Task,
        }
    }

    fn publish_awareness(
        &self,
        status: crate::observability::awareness::ScheduleRunStatus,
        duration_ms: Option<u64>,
        error_code: Option<String>,
    ) {
        use crate::observability::awareness::{
            AwarenessEntityScope, AwarenessHub, AwarenessPublishInput, RedactedOperationalState, ScheduleStateSnapshot,
        };
        let snap = ScheduleStateSnapshot {
            engine: Self::schedule_engine(self.kind),
            job_or_task_id: std::sync::Arc::clone(&self.target_id),
            status,
            duration_ms,
            next_run_at_ms: None,
            error_code,
        };
        AwarenessHub::global().publish(
            AwarenessPublishInput::new(
                self.kind,
                format!("schedule:{}:{}", self.kind, self.target_id),
                AwarenessEntityScope::system_global(Some(std::sync::Arc::clone(&self.workspace_id))),
                RedactedOperationalState::Schedule(snap),
            )
            .without_coalesce(),
        );
    }

    /// Queue `schedule_run_started` for a run of the job or task `id` of the
    /// scheduler `kind` (`cron` or `xin`).
    pub async fn start(
        config: &crate::config::Config,
        kind: &'static str,
        id: &str,
        mode: &'static str,
        name: Option<&str>,
    ) -> Self {
        let run = Self {
            hooks: HookManager::for_config_snapshot(config),
            identity: HookIdentity::for_schedule(kind, id, uuid::Uuid::new_v4().to_string()),
            kind,
            target_id: std::sync::Arc::from(id),
            workspace_id: std::sync::Arc::from(config.workspace_id().into_owned()),
            mode,
            name: name.map(str::to_string),
            started: std::time::Instant::now(),
        };
        run.publish_awareness(crate::observability::awareness::ScheduleRunStatus::Running, None, None);
        run.hooks
            .emit_for(
                &run.identity,
                HookEvent::ScheduleRunStarted,
                serde_json::json!({"mode": run.mode, "name": run.name}),
            )
            .await;
        run
    }

    /// Queue `schedule_run_finished` with the run's `status` (`success`,
    /// `failed` or `cancelled`) and the masked start of its output.
    pub async fn finish(&self, status: &str, output: &str) {
        use crate::observability::awareness::ScheduleRunStatus;
        let masked = crate::security::redaction::redact_secrets(output);
        let excerpt = masked.chars().take(OUTPUT_EXCERPT_CHARS).collect::<String>();
        let duration_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mapped_status = match status {
            "success" | "completed" | "ok" => ScheduleRunStatus::Completed,
            "cancelled" | "killed" => ScheduleRunStatus::Cancelled,
            "skipped" => ScheduleRunStatus::Skipped,
            _ => ScheduleRunStatus::Failed,
        };
        let error_code =
            (!matches!(mapped_status, ScheduleRunStatus::Completed | ScheduleRunStatus::Skipped)).then(|| {
                if excerpt.trim().is_empty() {
                    status.to_owned()
                } else {
                    excerpt.clone()
                }
            });
        self.publish_awareness(mapped_status, Some(duration_ms), error_code);
        self.hooks
            .emit_for(
                &self.identity,
                HookEvent::ScheduleRunFinished,
                serde_json::json!({
                    "mode": self.mode,
                    "name": self.name,
                    "status": status,
                    "duration_ms": duration_ms,
                    "output_excerpt": excerpt,
                }),
            )
            .await;
    }
}
