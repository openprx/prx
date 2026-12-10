//! Workspace `HEARTBEAT.md` bullet parser and recurring Xin system-task materializer.

use crate::config::{Config as RuntimeConfig, HeartbeatConfig as ScheduleSettings};
use crate::xin::store as xin_store;
use crate::xin::types::{ExecutionMode, NewXinTask, TaskKind, TaskPriority, XinTask, XinTaskPatch};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Namespace prefix identifying recurring Xin tasks derived from `HEARTBEAT.md`.
pub const HEARTBEAT_TASK_PREFIX: &str = "heartbeat:";

const MARKDOWN_FILENAME: &str = "HEARTBEAT.md";
const MIN_CADENCE_MINUTES: u32 = 5;
const SECONDS_PER_MINUTE: u64 = 60;
const MAX_CLOCK_HOUR: u8 = 23;

const INITIAL_HEARTBEAT_DOCUMENT: &str = concat!(
    "# Periodic Tasks\n\n",
    "# List recurring tasks below using `- ` Markdown bullets (one task per line).\n",
    "# OpenPRX reconciles active bullets into recurring system tasks.\n",
    "#\n",
    "# Examples:\n",
    "# - Summarize unread priority messages\n",
    "# - Audit pending project reminders\n",
);

/// Adapter binding `[heartbeat]` configuration to a specific workspace directory.
#[derive(Debug, Clone)]
pub struct WorkspaceHeartbeat {
    settings: ScheduleSettings,
    root_dir: PathBuf,
}

/// Public alias preserving the crate-wide `HeartbeatEngine` name.
pub type HeartbeatEngine = WorkspaceHeartbeat;

impl WorkspaceHeartbeat {
    /// Bind periodic schedule settings to `root_dir`.
    #[must_use]
    pub const fn new(settings: ScheduleSettings, root_dir: PathBuf) -> Self {
        Self { settings, root_dir }
    }

    /// Load `HEARTBEAT.md` from the workspace root and extract all `- ` bullet items.
    pub async fn collect_tasks(&self) -> anyhow::Result<Vec<String>> {
        let doc_path = self.root_dir.join(MARKDOWN_FILENAME);
        match tokio::fs::read_to_string(&doc_path).await {
            Ok(raw_markdown) => Ok(extract_dash_bullets(&raw_markdown)),
            Err(io_err) if io_err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(io_err) => Err(io_err.into()),
        }
    }

    /// Load all tasks from `HEARTBEAT.md` and render each into its full execution prompt.
    pub async fn collect_task_prompts(&self) -> anyhow::Result<Vec<String>> {
        let bullets = self.collect_tasks().await?;
        Ok(bullets.iter().map(|bullet| self.task_prompt(bullet)).collect())
    }

    /// Combine the configured base instruction with a single `HEARTBEAT.md` bullet.
    #[must_use]
    pub fn task_prompt(&self, bullet_text: &str) -> String {
        let base_prompt = &self.settings.prompt;
        format!("{base_prompt}\n\n[Heartbeat Task] {bullet_text}")
    }

    /// Synchronize `HEARTBEAT.md` bullets into durable recurring Xin system tasks.
    ///
    /// Task names derive deterministically from SHA-256 of the bullet text so
    /// reordering lines preserves task history; removed bullets are disabled in place.
    pub async fn materialize_xin_tasks(&self, runtime_cfg: &RuntimeConfig) -> anyhow::Result<Vec<XinTask>> {
        let bullets = self.collect_tasks().await?;
        let cadence_secs =
            u64::from(self.settings.interval_minutes.max(MIN_CADENCE_MINUTES)).saturating_mul(SECONDS_PER_MINUTE);

        let specs: Vec<NewXinTask> = bullets
            .iter()
            .map(|bullet| self.build_xin_spec(bullet, cadence_secs))
            .collect();
        let active_names: HashSet<String> = specs.iter().map(|spec| spec.name.clone()).collect();

        let mut synced = Vec::with_capacity(specs.len());
        for spec in &specs {
            let current = xin_store::ensure_system_task(runtime_cfg, spec)?;
            let drifted = current.description != spec.description
                || current.priority != spec.priority
                || current.payload != spec.payload
                || current.interval_secs != spec.interval_secs
                || !current.enabled;

            let reconciled = if drifted {
                let patch = XinTaskPatch {
                    description: spec.description.clone(),
                    priority: Some(spec.priority),
                    payload: Some(spec.payload.clone()),
                    interval_secs: Some(spec.interval_secs),
                    enabled: Some(true),
                    approval_grant_json: spec.approval_grant_json.clone(),
                    ..XinTaskPatch::default()
                };
                xin_store::update_task(runtime_cfg, &current.id, &patch)?
            } else {
                current
            };

            xin_store::make_task_due_if_never_run(runtime_cfg, &reconciled.id)?;
            synced.push(xin_store::get_task(runtime_cfg, &reconciled.id)?);
        }

        xin_store::disable_system_tasks_except(runtime_cfg, HEARTBEAT_TASK_PREFIX, &active_names)?;
        Ok(synced)
    }

    fn build_xin_spec(&self, bullet_text: &str, cadence_secs: u64) -> NewXinTask {
        NewXinTask {
            owner_id: None,
            topic_id: None,
            parent_task_id: None,
            source_message_event_id: None,
            name: content_derived_task_name(bullet_text),
            description: Some(format!("Materialized from HEARTBEAT.md: {bullet_text}")),
            kind: TaskKind::System,
            priority: TaskPriority::Normal,
            execution_mode: ExecutionMode::AgentSession,
            payload: self.task_prompt(bullet_text),
            recurring: true,
            interval_secs: cadence_secs,
            approval_grant_json: None,
        }
    }

    /// Identify whether a Xin task record originated from `HEARTBEAT.md` reconciliation.
    #[must_use]
    pub fn is_materialized_task(record: &XinTask) -> bool {
        record.kind == TaskKind::System && record.name.starts_with(HEARTBEAT_TASK_PREFIX)
    }

    /// Evaluate whether `local_hour` (`0..=23`) falls inside `settings.active_hours`.
    ///
    /// An unconfigured (fewer than two bounds) window permits execution at every valid hour.
    #[must_use]
    pub fn is_within_active_hours(settings: &ScheduleSettings, local_hour: u8) -> bool {
        if local_hour > MAX_CLOCK_HOUR {
            return false;
        }
        let (Some(&raw_open), Some(&raw_close)) = (settings.active_hours.first(), settings.active_hours.get(1)) else {
            return true;
        };
        let open_hour = raw_open.min(MAX_CLOCK_HOUR);
        let close_hour = raw_close.min(MAX_CLOCK_HOUR);

        if open_hour <= close_hour {
            (open_hour..=close_hour).contains(&local_hour)
        } else {
            local_hour >= open_hour || local_hour <= close_hour
        }
    }

    /// Write a starter `HEARTBEAT.md` template into `root_dir` when none exists yet.
    pub async fn ensure_heartbeat_file(root_dir: &Path) -> anyhow::Result<()> {
        let doc_path = root_dir.join(MARKDOWN_FILENAME);
        if !tokio::fs::try_exists(&doc_path).await.unwrap_or(false) {
            tokio::fs::write(&doc_path, INITIAL_HEARTBEAT_DOCUMENT).await?;
        }
        Ok(())
    }
}

fn content_derived_task_name(bullet_text: &str) -> String {
    let hash_bytes = Sha256::digest(bullet_text.as_bytes());
    format!("{HEARTBEAT_TASK_PREFIX}{}", hex::encode(hash_bytes))
}

fn extract_dash_bullets(markdown: &str) -> Vec<String> {
    let mut items = Vec::new();
    for raw_line in markdown.lines() {
        if let Some(body) = raw_line.trim().strip_prefix("- ") {
            items.push(body.to_owned());
        }
    }
    items
}

#[cfg(all(test, not(doctest)))]
#[path = "tests.rs"]
mod tests;
