use crate::channels::traits::{ChannelMessage, ChatKind};
use crate::tools::traits::{Tool, ToolCategory, ToolResult, ToolTier};
use anyhow::Context as _;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use rusqlite::{Connection, params};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(test)]
use tokio::sync::mpsc;

const DEFAULT_DELAY_SECONDS: u64 = 60;
const MAX_DELAY_SECONDS: u64 = 24 * 60 * 60;
const MAX_MESSAGE_CHARS: usize = 4_000;
const MAX_IN_MEMORY_JOBS: usize = 100;

const SCHEDULE_SCHEMA: &str = "PRAGMA journal_mode = WAL;
PRAGMA synchronous = FULL;
CREATE TABLE IF NOT EXISTS chat_scheduled_wakeups (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    project_key TEXT,
    due_at_rfc3339 TEXT NOT NULL,
    message TEXT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    error TEXT,
    created_at_rfc3339 TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_chat_scheduled_wakeups_session_status
    ON chat_scheduled_wakeups(session_id, status, id);";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScheduledInputStatus {
    Pending,
    Delivered,
    Cancelled,
    Failed,
}

impl ScheduledInputStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    fn from_stored(raw: &str) -> Self {
        match raw {
            "delivered" => Self::Delivered,
            "cancelled" => Self::Cancelled,
            "failed" => Self::Failed,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone)]
struct ScheduledInputJob {
    id: u64,
    due_at: DateTime<Utc>,
    message_preview: String,
    status: ScheduledInputStatus,
    error: Option<String>,
    abort_handle: Option<tokio::task::AbortHandle>,
}

#[derive(Debug, Default)]
struct ScheduledInputState {
    jobs: Vec<ScheduledInputJob>,
}

struct ScheduledInputStoreBinding {
    conn: Connection,
    session_id: String,
    project_key: Option<String>,
}

#[derive(Debug)]
struct StoredWakeupRow {
    id: u64,
    due_at_rfc3339: String,
    message: String,
    priority: bool,
    status: ScheduledInputStatus,
    error: Option<String>,
}

#[derive(Default)]
struct ScheduledInputInner {
    input_tx: Mutex<Option<crate::runtime::h2_entry::ChatInputSender>>,
    state: Arc<Mutex<ScheduledInputState>>,
    store: Arc<Mutex<Option<ScheduledInputStoreBinding>>>,
    next_id: AtomicU64,
}

impl Drop for ScheduledInputInner {
    fn drop(&mut self) {
        // Abort active timers on process/session teardown while leaving SQLite
        // `status = 'pending'` untouched so the next resumed session recovers them.
        let state = self.state.lock();
        for job in &state.jobs {
            if job.status == ScheduledInputStatus::Pending
                && let Some(handle) = &job.abort_handle
            {
                handle.abort();
            }
        }
    }
}

#[derive(Clone, Default)]
pub struct ScheduledInputHandle {
    inner: Arc<ScheduledInputInner>,
}

impl ScheduledInputHandle {
    pub(crate) fn set_input_sender(&self, input_tx: impl Into<crate::runtime::h2_entry::ChatInputSender>) {
        *self.inner.input_tx.lock() = Some(input_tx.into());
    }

    pub(crate) fn input_sender(&self) -> Option<crate::runtime::h2_entry::ChatInputSender> {
        self.inner.input_tx.lock().clone()
    }

    pub(crate) fn bind_session_store(
        &self,
        db_path: PathBuf,
        session_id: &str,
        project_key: Option<&str>,
        input_tx: impl Into<crate::runtime::h2_entry::ChatInputSender>,
    ) -> anyhow::Result<()> {
        let sender = input_tx.into();
        *self.inner.input_tx.lock() = Some(sender.clone());
        self.bind_store_with_sender(db_path, session_id, project_key, sender)
    }

    pub(crate) fn rebind_session_store(
        &self,
        db_path: PathBuf,
        session_id: &str,
        project_key: Option<&str>,
    ) -> anyhow::Result<()> {
        let Some(sender) = self.inner.input_tx.lock().clone() else {
            return Ok(());
        };
        self.bind_store_with_sender(db_path, session_id, project_key, sender)
    }

    fn bind_store_with_sender(
        &self,
        db_path: PathBuf,
        session_id: &str,
        project_key: Option<&str>,
        sender: crate::runtime::h2_entry::ChatInputSender,
    ) -> anyhow::Result<()> {
        // Detach in-memory timers of any previous session without altering SQLite rows.
        {
            let mut state = self.inner.state.lock();
            for job in &state.jobs {
                if job.status == ScheduledInputStatus::Pending
                    && let Some(handle) = &job.abort_handle
                {
                    handle.abort();
                }
            }
            state.jobs.clear();
        }

        let conn = open_schedule_connection(&db_path)?;
        let max_id = read_max_wakeup_id(&conn)?;
        self.inner
            .next_id
            .fetch_max(max_id.saturating_add(1).max(1), Ordering::Relaxed);
        let rows = load_session_wakeups(&conn, session_id)?;

        {
            let mut store_guard = self.inner.store.lock();
            *store_guard = Some(ScheduledInputStoreBinding {
                conn,
                session_id: session_id.to_string(),
                project_key: project_key.map(str::to_string),
            });
        }

        let now = Utc::now();
        let mut hydrated_jobs = Vec::with_capacity(rows.len());
        for row in rows {
            let due_at =
                DateTime::parse_from_rfc3339(&row.due_at_rfc3339).map_or(now, |parsed| parsed.with_timezone(&Utc));
            let abort_handle = if row.status == ScheduledInputStatus::Pending {
                let wait = if due_at <= now {
                    std::time::Duration::ZERO
                } else {
                    (due_at - now)
                        .to_std()
                        .unwrap_or_else(|_| std::time::Duration::from_millis(1))
                };
                let content = format_scheduled_content(&row.message, row.priority);
                Some(spawn_wakeup_delivery_task(
                    row.id,
                    wait,
                    content,
                    sender.clone(),
                    Arc::clone(&self.inner.state),
                    Arc::clone(&self.inner.store),
                    session_id.to_string(),
                ))
            } else {
                None
            };
            hydrated_jobs.push(ScheduledInputJob {
                id: row.id,
                due_at,
                message_preview: truncate_chars(&row.message, 160),
                status: row.status,
                error: row.error,
                abort_handle,
            });
        }
        if hydrated_jobs.len() > MAX_IN_MEMORY_JOBS {
            let keep_from = hydrated_jobs.len().saturating_sub(MAX_IN_MEMORY_JOBS);
            // Only trim non-pending historical entries so recovered pending timers remain tracked.
            let mut retained = Vec::with_capacity(MAX_IN_MEMORY_JOBS);
            for (idx, job) in hydrated_jobs.into_iter().enumerate() {
                if idx >= keep_from || job.status == ScheduledInputStatus::Pending {
                    retained.push(job);
                }
            }
            self.inner.state.lock().jobs = retained;
        } else {
            self.inner.state.lock().jobs = hydrated_jobs;
        }
        Ok(())
    }
}

pub struct ScheduledInputTool {
    handle: ScheduledInputHandle,
}

impl ScheduledInputTool {
    #[must_use]
    pub fn new(handle: ScheduledInputHandle) -> Self {
        handle.inner.next_id.fetch_max(1, Ordering::Relaxed);
        Self { handle }
    }

    fn execute_list(&self) -> ToolResult {
        let state = self.handle.inner.state.lock();
        if state.jobs.is_empty() {
            return ToolResult {
                success: true,
                output: "No scheduled chat wake-ups.".to_string(),
                error: None,
            };
        }
        let mut lines = Vec::with_capacity(state.jobs.len() + 1);
        lines.push("Scheduled chat wake-ups:".to_string());
        for job in state.jobs.iter().rev().take(25).rev() {
            let error = job
                .error
                .as_deref()
                .map(|error| format!(" error={error}"))
                .unwrap_or_default();
            lines.push(format!(
                "- id={} status={} due_at={} message={}{}",
                job.id,
                job.status.as_str(),
                job.due_at.to_rfc3339(),
                job.message_preview,
                error
            ));
        }
        ToolResult {
            success: true,
            output: lines.join("\n"),
            error: None,
        }
    }

    fn execute_cancel(&self, id: u64) -> ToolResult {
        let cancelled = {
            let mut state = self.handle.inner.state.lock();
            let Some(job) = state.jobs.iter_mut().find(|job| job.id == id) else {
                return ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!("No scheduled chat wake-up with id={id}.")),
                };
            };
            if job.status != ScheduledInputStatus::Pending {
                return ToolResult {
                    success: false,
                    output: String::new(),
                    error: Some(format!(
                        "Scheduled chat wake-up id={} is already {}.",
                        id,
                        job.status.as_str()
                    )),
                };
            }
            if let Some(handle) = job.abort_handle.take() {
                handle.abort();
            }
            job.status = ScheduledInputStatus::Cancelled;
            true
        };
        if cancelled
            && let Some(binding) = self.handle.inner.store.lock().as_ref()
            && let Err(err) = update_wakeup_status(
                &binding.conn,
                &binding.session_id,
                id,
                ScheduledInputStatus::Cancelled,
                None,
            )
        {
            tracing::warn!(
                id,
                error = %crate::agent::diagnostics::error_class(&err),
                "failed to persist cancelled chat_schedule status"
            );
        }
        ToolResult {
            success: true,
            output: format!("Cancelled scheduled chat wake-up id={id}."),
            error: None,
        }
    }

    fn execute_schedule(&self, message: &str, delay_seconds: u64, priority: bool) -> ToolResult {
        let Some(input_tx) = self.handle.inner.input_tx.lock().clone() else {
            return ToolResult {
                success: false,
                output: String::new(),
                error: Some("chat_schedule is not ready: main input sender has not been attached.".to_string()),
            };
        };
        let message = truncate_chars(message.trim(), MAX_MESSAGE_CHARS);
        if message.is_empty() {
            return ToolResult {
                success: false,
                output: String::new(),
                error: Some("Missing non-empty `message` for action=schedule.".to_string()),
            };
        }
        let delay_seconds = delay_seconds.clamp(1, MAX_DELAY_SECONDS);
        let now = Utc::now();
        let due_at = now + chrono::Duration::seconds(delay_seconds as i64);

        let (id, session_id_for_task) = {
            let store_guard = self.handle.inner.store.lock();
            store_guard.as_ref().map_or_else(
                || (self.handle.inner.next_id.fetch_add(1, Ordering::Relaxed), String::new()),
                |binding| match insert_wakeup_row(
                    &binding.conn,
                    &binding.session_id,
                    binding.project_key.as_deref(),
                    &due_at,
                    &message,
                    priority,
                    &now,
                ) {
                    Ok(row_id) => {
                        self.handle
                            .inner
                            .next_id
                            .fetch_max(row_id.saturating_add(1), Ordering::Relaxed);
                        (row_id, binding.session_id.clone())
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %crate::agent::diagnostics::error_class(&err),
                            "failed to persist scheduled wakeup; falling back to in-memory id"
                        );
                        (
                            self.handle.inner.next_id.fetch_add(1, Ordering::Relaxed),
                            binding.session_id.clone(),
                        )
                    }
                },
            )
        };

        let content = format_scheduled_content(&message, priority);
        let abort_handle = spawn_wakeup_delivery_task(
            id,
            std::time::Duration::from_secs(delay_seconds),
            content,
            input_tx,
            Arc::clone(&self.handle.inner.state),
            Arc::clone(&self.handle.inner.store),
            session_id_for_task,
        );

        let mut pruned_ids = Vec::new();
        {
            let mut state = self.handle.inner.state.lock();
            state.jobs.push(ScheduledInputJob {
                id,
                due_at,
                message_preview: truncate_chars(&message, 160),
                status: ScheduledInputStatus::Pending,
                error: None,
                abort_handle: Some(abort_handle),
            });
            if state.jobs.len() > MAX_IN_MEMORY_JOBS {
                let excess = state.jobs.len().saturating_sub(MAX_IN_MEMORY_JOBS);
                for job in state.jobs.drain(0..excess) {
                    if job.status == ScheduledInputStatus::Pending {
                        if let Some(handle) = job.abort_handle {
                            handle.abort();
                        }
                        pruned_ids.push(job.id);
                    }
                }
            }
        }
        if !pruned_ids.is_empty()
            && let Some(binding) = self.handle.inner.store.lock().as_ref()
        {
            for pruned_id in pruned_ids {
                let _ = update_wakeup_status(
                    &binding.conn,
                    &binding.session_id,
                    pruned_id,
                    ScheduledInputStatus::Cancelled,
                    Some("pruned by queue capacity"),
                );
            }
        }
        ToolResult {
            success: true,
            output: format!(
                "Scheduled chat wake-up id={id} delay_seconds={delay_seconds} due_at={} priority={priority}.",
                due_at.to_rfc3339()
            ),
            error: None,
        }
    }
}

impl ScheduledInputTool {
    fn execution_schema(&self) -> &'static std::sync::Arc<serde_json::Value> {
        static SCHEMA: std::sync::LazyLock<std::sync::Arc<serde_json::Value>> = std::sync::LazyLock::new(|| {
            std::sync::Arc::new({
                crate::tools::schema::with_action_requirements(
                    json!({
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["schedule", "list", "cancel"],
                                "description": "'schedule' creates a future main-session wake-up; 'list' shows pending, delivered and cancelled wake-ups; 'cancel' aborts a pending wake-up."
                            },
                            "message": {
                                "type": "string",
                                "description": "Message to inject into the main chat session when the wake-up fires; required for 'schedule'."
                            },
                            "delay_seconds": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": MAX_DELAY_SECONDS,
                                "default": DEFAULT_DELAY_SECONDS,
                                "description": "Delay before injecting the message for 'schedule'. Defaults to 60 seconds."
                            },
                            "priority": {
                                "type": "boolean",
                                "default": false,
                                "description": "When true, 'schedule' injects the wake-up as a priority /now message."
                            },
                            "id": {
                                "type": "integer",
                                "minimum": 1,
                                "description": "Wake-up id; required for 'cancel' and reported by 'list'."
                            }
                        }
                        ,
                        "required": ["action"]
                    }),
                    "action",
                    &[
                        crate::tools::schema::ActionRequirement {
                            action: "schedule",
                            required: &["message"],
                        },
                        crate::tools::schema::ActionRequirement {
                            action: "cancel",
                            required: &["id"],
                        },
                    ],
                )
            })
        });
        &SCHEMA
    }
}

#[async_trait]
impl Tool for ScheduledInputTool {
    fn name(&self) -> &str {
        "chat_schedule"
    }

    fn description(&self) -> &str {
        "Schedule a future message back into the current PRX chat main session: 'schedule' creates a wake-up, 'list' shows pending, delivered and cancelled wake-ups, and 'cancel' aborts a pending one. Use this for dispatcher self-wake observation loops after the current turn completes."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        crate::tools::schema::publish_flat_schema(self.execution_schema())
    }

    fn execution_parameters_schema(&self) -> Option<std::sync::Arc<serde_json::Value>> {
        Some(std::sync::Arc::clone(self.execution_schema()))
    }

    fn process_worker_compatible(&self) -> bool {
        false
    }

    async fn execute(&self, mut args: serde_json::Value) -> anyhow::Result<ToolResult> {
        crate::tools::schema::validate_execution_contract(self.name(), self.execution_schema(), &mut args)?;
        let action = args
            .get("action")
            .and_then(|value| value.as_str())
            .unwrap_or("schedule");
        let result = match action {
            "schedule" => {
                let Some(message) = args.get("message").and_then(|value| value.as_str()) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Missing `message` for action=schedule.".to_string()),
                    });
                };
                let delay_seconds = args
                    .get("delay_seconds")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(DEFAULT_DELAY_SECONDS);
                let priority = args.get("priority").and_then(|value| value.as_bool()).unwrap_or(false);
                self.execute_schedule(message, delay_seconds, priority)
            }
            "list" => self.execute_list(),
            "cancel" => {
                let Some(id) = args.get("id").and_then(|value| value.as_u64()) else {
                    return Ok(ToolResult {
                        success: false,
                        output: String::new(),
                        error: Some("Missing numeric `id` for action=cancel.".to_string()),
                    });
                };
                self.execute_cancel(id)
            }
            other => ToolResult {
                success: false,
                output: String::new(),
                error: Some(format!("Invalid chat_schedule action `{other}`.")),
            },
        };
        Ok(result)
    }

    fn tier(&self) -> ToolTier {
        ToolTier::Core
    }

    fn categories(&self) -> &'static [ToolCategory] {
        &[ToolCategory::Scheduling, ToolCategory::Automation]
    }
}

fn format_scheduled_content(message: &str, priority: bool) -> String {
    if priority {
        format!("/now {message}")
    } else {
        message.to_string()
    }
}

fn spawn_wakeup_delivery_task(
    id: u64,
    wait: std::time::Duration,
    content: String,
    input_tx: crate::runtime::h2_entry::ChatInputSender,
    state: Arc<Mutex<ScheduledInputState>>,
    store: Arc<Mutex<Option<ScheduledInputStoreBinding>>>,
    expected_session_id: String,
) -> tokio::task::AbortHandle {
    tokio::spawn(async move {
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let msg = scheduled_channel_message(id, content);
        let send_result = input_tx.send(msg).await;
        match send_result {
            Ok(()) => {
                if let Some(binding) = store.lock().as_ref()
                    && binding.session_id == expected_session_id
                    && let Err(err) = update_wakeup_status(
                        &binding.conn,
                        &binding.session_id,
                        id,
                        ScheduledInputStatus::Delivered,
                        None,
                    )
                {
                    tracing::warn!(
                        id,
                        error = %crate::agent::diagnostics::error_class(&err),
                        "failed to mark chat_schedule row delivered"
                    );
                }
                let mut state_guard = state.lock();
                if let Some(job) = state_guard.jobs.iter_mut().find(|job| job.id == id) {
                    job.status = ScheduledInputStatus::Delivered;
                    job.abort_handle = None;
                }
            }
            Err(()) => {
                // When backed by SQLite, a closed `input_tx` means the chat process is
                // shutting down: keep `status = 'pending'` in SQLite so the next resumed
                // process delivers this wake-up instead of losing it.
                let has_durable_store = store.lock().is_some();
                let mut state_guard = state.lock();
                if let Some(job) = state_guard.jobs.iter_mut().find(|job| job.id == id) {
                    job.abort_handle = None;
                    if !has_durable_store {
                        job.status = ScheduledInputStatus::Failed;
                        job.error = Some("chat input queue is closed".into());
                    }
                }
            }
        }
    })
    .abort_handle()
}

fn open_schedule_connection(path: &Path) -> anyhow::Result<Connection> {
    if let Some(parent) = path.parent() {
        crate::util::create_private_dir_all(parent)
            .with_context(|| format!("failed to create chat schedule directory {}", parent.display()))?;
    }
    precreate_private_schedule_db(path);
    let mut conn =
        Connection::open(path).with_context(|| format!("failed to open chat schedule database {}", path.display()))?;
    crate::runtime::sqlite_pool::install_busy_handler(&mut conn)
        .context("failed to install busy handler on chat schedule database")?;
    conn.execute_batch(SCHEDULE_SCHEMA)
        .with_context(|| format!("failed to migrate chat schedule database {}", path.display()))?;
    restrict_schedule_db_permissions(path);
    Ok(conn)
}

fn precreate_private_schedule_db(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(path);
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn restrict_schedule_db_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        for suffix in ["", "-wal", "-shm"] {
            let mut candidate = path.as_os_str().to_os_string();
            candidate.push(suffix);
            let target = PathBuf::from(candidate);
            if target.exists() {
                let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn read_max_wakeup_id(conn: &Connection) -> anyhow::Result<u64> {
    let max_id: i64 = conn
        .query_row("SELECT COALESCE(MAX(id), 0) FROM chat_scheduled_wakeups", [], |row| {
            row.get(0)
        })
        .context("failed to read max chat_scheduled_wakeups id")?;
    Ok(u64::try_from(max_id).unwrap_or(0))
}

fn insert_wakeup_row(
    conn: &Connection,
    session_id: &str,
    project_key: Option<&str>,
    due_at: &DateTime<Utc>,
    message: &str,
    priority: bool,
    created_at: &DateTime<Utc>,
) -> anyhow::Result<u64> {
    conn.execute(
        "INSERT INTO chat_scheduled_wakeups
            (session_id, project_key, due_at_rfc3339, message, priority, status, error, created_at_rfc3339)
         VALUES (?1, ?2, ?3, ?4, ?5, 'pending', NULL, ?6)",
        params![
            session_id,
            project_key,
            due_at.to_rfc3339(),
            message,
            i64::from(priority),
            created_at.to_rfc3339(),
        ],
    )
    .context("failed to insert chat_scheduled_wakeups row")?;
    Ok(u64::try_from(conn.last_insert_rowid()).unwrap_or(1))
}

fn update_wakeup_status(
    conn: &Connection,
    session_id: &str,
    id: u64,
    status: ScheduledInputStatus,
    error: Option<&str>,
) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE chat_scheduled_wakeups
         SET status = ?1, error = ?2
         WHERE id = ?3 AND session_id = ?4",
        params![
            status.as_str(),
            error,
            i64::try_from(id).unwrap_or(i64::MAX),
            session_id,
        ],
    )
    .context("failed to update chat_scheduled_wakeups status")?;
    Ok(())
}

fn load_session_wakeups(conn: &Connection, session_id: &str) -> anyhow::Result<Vec<StoredWakeupRow>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, due_at_rfc3339, message, priority, status, error
             FROM chat_scheduled_wakeups
             WHERE session_id = ?1
             ORDER BY id ASC",
        )
        .context("failed to prepare chat_scheduled_wakeups query")?;
    let mapped = stmt
        .query_map(params![session_id], |row| {
            let raw_id: i64 = row.get(0)?;
            let raw_priority: i64 = row.get(3)?;
            let raw_status: String = row.get(4)?;
            Ok(StoredWakeupRow {
                id: u64::try_from(raw_id).unwrap_or(1),
                due_at_rfc3339: row.get(1)?,
                message: row.get(2)?,
                priority: raw_priority != 0,
                status: ScheduledInputStatus::from_stored(&raw_status),
                error: row.get(5)?,
            })
        })
        .context("failed to read chat_scheduled_wakeups rows")?;
    let mut rows = Vec::new();
    for item in mapped {
        rows.push(item.context("failed to decode chat_scheduled_wakeups row")?);
    }
    Ok(rows)
}

fn scheduled_channel_message(id: u64, content: String) -> ChannelMessage {
    ChannelMessage {
        id: format!("chat-schedule-{id}"),
        sender: "prx-scheduler".to_string(),
        reply_target: "terminal".to_string(),
        content,
        channel: "terminal".to_string(),
        timestamp: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs()),
        chat_kind: ChatKind::Dm,
        chat_title: Some("Scheduled chat wake-up".to_string()),
        sender_display: Some("PRX Scheduler".to_string()),
        thread_ts: None,
        mentioned_uuids: Vec::new(),
        mentioned: false,
        is_group_hint: false,
        sender_is_bot: true,
    }
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = input.chars().take(keep).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::schema::validate_tool_arguments;
    use crate::tools::traits::Tool;

    /// The shared action contract every action-dispatched tool is held to:
    /// the tool-list description and the `action` parameter's own description
    /// must each name every enumerated action, and no parameter may ship
    /// undescribed.
    #[tokio::test]
    async fn chat_schedule_action_tool_contract() {
        let tool = ScheduledInputTool::new(ScheduledInputHandle::default());
        crate::tools::schema::assert_flat_execution_contract(&tool, tool.execution_schema()).await;
        crate::tools::schema::action_contract::assert_action_tool_contract(
            tool.name(),
            tool.description(),
            tool.execution_schema(),
        );
    }

    #[test]
    fn schema_declares_action_specific_requirements() {
        let tool = ScheduledInputTool::new(ScheduledInputHandle::default());
        let schema = tool.execution_schema();

        assert!(
            !validate_tool_arguments(schema, &json!({})).is_empty(),
            "expected a non-empty value"
        );
        assert!(
            !validate_tool_arguments(schema, &json!({"action": "schedule"})).is_empty(),
            "expected a non-empty value"
        );
        assert!(
            !validate_tool_arguments(schema, &json!({"action": "cancel"})).is_empty(),
            "expected a non-empty value"
        );
        assert!(
            validate_tool_arguments(schema, &json!({"action": "schedule", "message": "wake"})).is_empty(),
            "expected an empty value"
        );
        assert!(
            validate_tool_arguments(schema, &json!({"action": "cancel", "id": 1})).is_empty(),
            "expected an empty value"
        );
        assert!(
            validate_tool_arguments(schema, &json!({"action": "list"})).is_empty(),
            "expected an empty value"
        );
    }

    #[tokio::test]
    async fn schedule_delivers_message_to_input_sender() {
        let handle = ScheduledInputHandle::default();
        let (tx, mut rx) = mpsc::channel(2);
        handle.set_input_sender(tx);
        let tool = ScheduledInputTool::new(handle.clone());

        let result = tool
            .execute(json!({
                "action": "schedule",
                "message": "observe sessions now",
                "delay_seconds": 1
            }))
            .await
            .unwrap();

        assert!(result.success, "{result:?}");
        let msg = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("scheduled message should arrive")
            .expect("input channel remains open");
        assert_eq!(msg.sender, "prx-scheduler");
        assert_eq!(msg.content, "observe sessions now");

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let list = tool.execute(json!({"action": "list"})).await.unwrap();
        assert!(list.output.contains("status=delivered"), "{}", list.output);
    }

    #[tokio::test]
    async fn cancel_prevents_pending_delivery() {
        let handle = ScheduledInputHandle::default();
        let (tx, mut rx) = mpsc::channel(2);
        handle.set_input_sender(tx);
        let tool = ScheduledInputTool::new(handle.clone());

        let result = tool
            .execute(json!({
                "action": "schedule",
                "message": "should not arrive",
                "delay_seconds": 60
            }))
            .await
            .unwrap();
        assert!(result.success, "{result:?}");
        let id = result
            .output
            .split("id=")
            .nth(1)
            .and_then(|tail| tail.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .expect("schedule output includes id");

        let cancel = tool.execute(json!({"action": "cancel", "id": id})).await.unwrap();
        assert!(cancel.success, "{cancel:?}");
        assert!(rx.try_recv().is_err());

        let list = tool.execute(json!({"action": "list"})).await.unwrap();
        assert!(list.output.contains("status=cancelled"), "{}", list.output);
    }

    #[tokio::test]
    async fn first_schedule_id_matches_schema_minimum() {
        let handle = ScheduledInputHandle::default();
        let (tx, _rx) = mpsc::channel(2);
        handle.set_input_sender(tx);
        let tool = ScheduledInputTool::new(handle);

        let result = tool
            .execute(json!({
                "action": "schedule",
                "message": "schema-visible id",
                "delay_seconds": 60
            }))
            .await
            .unwrap();

        assert!(result.success, "{result:?}");
        assert!(result.output.contains("id=1 "), "{}", result.output);
    }

    #[tokio::test]
    async fn pruned_pending_jobs_are_aborted_before_becoming_invisible() {
        let handle = ScheduledInputHandle::default();
        let (tx, mut rx) = mpsc::channel(200);
        handle.set_input_sender(tx);
        let tool = ScheduledInputTool::new(handle);

        for idx in 0..101 {
            let result = tool
                .execute(json!({
                    "action": "schedule",
                    "message": format!("wake-{idx}"),
                    "delay_seconds": 1
                }))
                .await
                .unwrap();
            assert!(result.success, "{result:?}");
        }

        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        let mut delivered = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            delivered.push(msg.content);
        }

        assert_eq!(delivered.len(), 100, "{delivered:?}");
        assert!(
            !delivered.iter().any(|content| content == "wake-0"),
            "pruned wake-up must not be delivered after it is no longer listable/cancellable: {delivered:?}"
        );
        assert!(delivered.iter().any(|content| content == "wake-100"));
    }

    #[tokio::test]
    async fn durable_store_recovers_overdue_and_future_wakeups_after_handle_drop_with_session_isolation() {
        let tempdir = tempfile::TempDir::new().expect("test: tempdir");
        let db_path = tempdir.path().join("state").join("chat-schedule.db");

        // Session A schedules two wake-ups (1s and 2s), then exits (drops handle & tool)
        // before either timer fires. Session B also schedules a 1s wake-up.
        {
            let handle_a = ScheduledInputHandle::default();
            let (tx_a, mut rx_a) = mpsc::channel(8);
            handle_a
                .bind_session_store(db_path.clone(), "session-a", Some("proj:a"), tx_a)
                .expect("test: bind session-a store");
            let tool_a = ScheduledInputTool::new(handle_a.clone());

            let r1 = tool_a
                .execute(json!({
                    "action": "schedule",
                    "message": "overdue-after-exit",
                    "delay_seconds": 1,
                    "priority": true
                }))
                .await
                .expect("test: schedule overdue");
            assert!(r1.success, "{r1:?}");

            let r2 = tool_a
                .execute(json!({
                    "action": "schedule",
                    "message": "future-after-exit",
                    "delay_seconds": 2
                }))
                .await
                .expect("test: schedule future");
            assert!(r2.success, "{r2:?}");
            assert!(rx_a.try_recv().is_err(), "nothing should fire before 1s");

            let handle_b = ScheduledInputHandle::default();
            let (tx_b, _rx_b) = mpsc::channel(8);
            handle_b
                .bind_session_store(db_path.clone(), "session-b", Some("proj:b"), tx_b)
                .expect("test: bind session-b store");
            let tool_b = ScheduledInputTool::new(handle_b.clone());
            let rb = tool_b
                .execute(json!({
                    "action": "schedule",
                    "message": "other-session-secret",
                    "delay_seconds": 1
                }))
                .await
                .expect("test: schedule session-b");
            assert!(rb.success, "{rb:?}");
            // Both handles and tools drop at end of block, aborting in-memory timers.
        }

        // Wait 1.15s so the 1s wake-up becomes overdue while the 2s wake-up is still in the future.
        tokio::time::sleep(std::time::Duration::from_millis(1_150)).await;

        let resumed_a = ScheduledInputHandle::default();
        let (tx_resumed, mut rx_resumed) = mpsc::channel(8);
        resumed_a
            .bind_session_store(db_path.clone(), "session-a", Some("proj:a"), tx_resumed)
            .expect("test: rebind session-a store");
        let resumed_tool_a = ScheduledInputTool::new(resumed_a.clone());

        // Overdue wake-up must arrive immediately upon rebinding.
        let first = tokio::time::timeout(std::time::Duration::from_millis(300), rx_resumed.recv())
            .await
            .expect("test: overdue wake-up delivered immediately on resume")
            .expect("test: channel open");
        assert_eq!(first.content, "/now overdue-after-exit");

        // Future wake-up must arrive once the remaining ~0.85s elapses.
        let second = tokio::time::timeout(std::time::Duration::from_secs(3), rx_resumed.recv())
            .await
            .expect("test: future wake-up delivered on remaining schedule")
            .expect("test: channel open");
        assert_eq!(second.content, "future-after-exit");

        // Session B's overdue wake-up must NOT leak into Session A.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            rx_resumed.try_recv().is_err(),
            "session-b wake-ups must stay isolated from session-a"
        );

        let list_a = resumed_tool_a
            .execute(json!({"action": "list"}))
            .await
            .expect("test: list session-a");
        assert!(
            !list_a.output.contains("other-session-secret"),
            "session-a list must exclude session-b rows: {}",
            list_a.output
        );
        assert_eq!(
            list_a.output.matches("status=delivered").count(),
            2,
            "both session-a wake-ups must be marked delivered: {}",
            list_a.output
        );
    }
}
