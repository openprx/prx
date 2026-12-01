//! Core types for the xin autonomous task engine.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use crate::tools::execution::JobOrigin;

/// Task lifecycle: Pending → Running → Completed | Failed | Stale | Cancelled.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Stale,
    Cancelled,
}

impl TaskStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stale => "stale",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "stale" => Self::Stale,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// Discriminates built-in system tasks from user-defined ones.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// Built-in autonomous system task (evolution, fitness, hygiene).
    System,
    /// User/LLM-created task.
    User,
}

impl TaskKind {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "system" => Self::System,
            _ => Self::User,
        }
    }
}

/// Priority affects execution ordering within a tick.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum TaskPriority {
    Low = 0,
    Normal = 1,
    High = 2,
    Critical = 3,
}

impl TaskPriority {
    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    pub const fn from_i32(v: i32) -> Self {
        match v {
            0 => Self::Low,
            2 => Self::High,
            3 => Self::Critical,
            _ => Self::Normal,
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "low" => Self::Low,
            "high" => Self::High,
            "critical" => Self::Critical,
            _ => Self::Normal,
        }
    }
}

/// Execution mode: how the task runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    /// Run a built-in Rust function (system tasks).
    Internal,
    /// Run as an isolated LLM agent session.
    AgentSession,
    /// Run as a shell command.
    Shell,
}

impl ExecutionMode {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::AgentSession => "agent_session",
            Self::Shell => "shell",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "internal" => Self::Internal,
            "shell" => Self::Shell,
            _ => Self::AgentSession,
        }
    }
}

/// Core task struct persisted in SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XinTask {
    pub id: String,
    pub owner_id: Option<String>,
    pub topic_id: Option<String>,
    pub parent_task_id: Option<String>,
    pub source_message_event_id: Option<String>,
    /// Session whose turn created the task (attribution only, never
    /// authority). `None` for CLI, gateway, built-in and heartbeat work.
    pub origin_session_key: Option<String>,
    /// Run whose turn created the task (attribution only).
    pub origin_run_id: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub kind: TaskKind,
    pub status: TaskStatus,
    pub priority: TaskPriority,
    pub execution_mode: ExecutionMode,
    /// For AgentSession: the prompt. For Shell: the command. For Internal: the handler key.
    pub payload: String,
    /// Whether this task repeats after completion.
    pub recurring: bool,
    /// Interval in seconds for recurring tasks.
    pub interval_secs: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub next_run_at: DateTime<Utc>,
    pub last_status: Option<String>,
    pub last_output: Option<String>,
    pub run_count: u64,
    pub fail_count: u64,
    pub enabled: bool,
    /// Runtime-created approval grant for delayed shell execution.
    pub approval_grant_json: Option<String>,
    /// Who created this task, and so whose authority an agent run of it
    /// executes under (CRON-ORIGIN). Fixed at creation.
    #[serde(default)]
    pub origin: JobOrigin,
    /// Whether a scheduled run replays the earlier runs of this task's session.
    #[serde(default)]
    pub context: crate::cron::ScheduledContext,
    /// Where this task's finished result is surfaced to the owner.
    #[serde(default)]
    pub deliver: crate::cron::ScheduledDeliver,
    /// The provider and model of the turn that created the task, recorded at
    /// creation; `None` off a model turn (CLI, gateway, built-in work). An
    /// agent run uses them unless a named agent created the task.
    #[serde(default)]
    pub origin_provider: Option<String>,
    #[serde(default)]
    pub origin_model: Option<String>,
}

/// Input for creating a new task.
#[derive(Debug, Clone)]
pub struct NewXinTask {
    pub owner_id: Option<String>,
    pub topic_id: Option<String>,
    pub parent_task_id: Option<String>,
    pub source_message_event_id: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub kind: TaskKind,
    pub priority: TaskPriority,
    pub execution_mode: ExecutionMode,
    pub payload: String,
    pub recurring: bool,
    pub interval_secs: u64,
    pub approval_grant_json: Option<String>,
}

/// Which session and run created a task or goal. Attribution only: the run's
/// authority still comes from its origin and creator stamp. Both are `None`
/// for CLI, gateway, built-in and heartbeat work.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XinWorkLink {
    pub session_key: Option<String>,
    pub run_id: Option<String>,
}

/// Patch struct for updating tasks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct XinTaskPatch {
    pub name: Option<String>,
    pub description: Option<String>,
    pub priority: Option<TaskPriority>,
    pub payload: Option<String>,
    pub interval_secs: Option<u64>,
    pub enabled: Option<bool>,
    pub context: Option<crate::cron::ScheduledContext>,
    /// Set by the xin tool's `add` and `update` actions. The tool parses the
    /// closed enum (`note`, `message`, `none`) itself and refuses anything else.
    pub deliver: Option<crate::cron::ScheduledDeliver>,
    #[serde(skip)]
    pub approval_grant_json: Option<String>,
    /// The rewriting call's level and agent, set only by the runtime. A
    /// payload change records it, and `None` records neither, so a task
    /// rewritten off the tool path runs at Main's level.
    #[serde(skip)]
    pub creator: Option<crate::security::agent_level::CreatorStamp>,
    /// Which surface rewrote the payload (D-107 amendment), set only by the
    /// runtime. A payload change records it, and `None` records
    /// `agent_tool`: an agent tool that rewrites an operator task's command
    /// makes it an agent task.
    #[serde(skip)]
    pub created_via: Option<crate::cron::JobCreator>,
}

/// Append-only execution and lifecycle event for a Xin task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XinTaskEvent {
    pub id: i64,
    pub event_id: String,
    pub task_id: String,
    pub workspace_id: String,
    pub owner_id: Option<String>,
    pub topic_id: Option<String>,
    pub parent_task_id: Option<String>,
    pub source_message_event_id: Option<String>,
    pub event_type: String,
    pub status: Option<String>,
    pub payload_json: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// One persisted execution attempt for a legacy/recurring Xin task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XinRun {
    pub id: i64,
    pub task_id: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub status: String,
    pub output: Option<String>,
    pub duration_ms: i64,
}

/// Goal-level status: the user-visible progress of a multi-step intent.
///
/// A `XinGoal` aggregates the state of its steps, which form a dependency
/// graph; the store recomputes the status inside every step transition.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GoalStatus {
    /// No step has been claimed yet.
    Pending,
    /// A step was claimed.
    Running,
    /// Every step is completed or skipped.
    Completed,
    /// A step failed terminally (its `max_attempts` was reached) and no step
    /// that could still run is left.
    Failed,
    /// The goal was cancelled by an operator/owner.
    Cancelled,
}

impl GoalStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// Step-level status: the execution-engine-visible atomic state.
///
/// A step moves Pending → Claimed → Running → Completed. A failed attempt
/// returns it to Pending behind a retry backoff, without a ceiling unless the
/// step sets `max_attempts`; reaching that makes it `Failed`. `Skipped` counts
/// as satisfied for its dependents. When a lease expires while a step is
/// Claimed/Running it is reset to `Stale` and may be re-claimed by any worker.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum StepStatus {
    Pending,
    Claimed,
    Running,
    Completed,
    Failed,
    Skipped,
    Stale,
}

impl StepStatus {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Claimed => "claimed",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Stale => "stale",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "claimed" => Self::Claimed,
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "skipped" => Self::Skipped,
            "stale" => Self::Stale,
            _ => Self::Pending,
        }
    }
}

/// A user-visible goal that owns a dependency graph of execution steps.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XinGoal {
    /// UUID v4.
    pub id: String,
    pub owner_id: Option<String>,
    pub topic_id: Option<String>,
    /// Supports nested goals / sub-goals.
    pub parent_task_id: Option<String>,
    pub source_message_event_id: Option<String>,
    /// Session whose turn created the goal (attribution only, never
    /// authority).
    pub origin_session_key: Option<String>,
    /// Run whose turn created the goal (attribution only).
    pub origin_run_id: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub kind: TaskKind,
    pub status: GoalStatus,
    pub priority: TaskPriority,
    /// Steps completed or skipped.
    pub steps_completed: u32,
    /// Steps terminally failed.
    pub steps_failed: u32,
    /// All steps.
    pub steps_total: u32,
    /// Provider a step without its own runs on (`None`: the configured default).
    pub default_provider: Option<String>,
    /// Model a step without its own runs on (`None`: the configured default).
    pub default_model: Option<String>,
    /// Where the goal's one result is surfaced to the owner.
    pub deliver: crate::cron::ScheduledDeliver,
    /// When the result of the finished goal was recorded (`None`: pending).
    pub result_recorded_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// When the goal completed or failed.
    pub completed_at: Option<DateTime<Utc>>,
    /// Output of the sink steps of a completed goal, or of the failed steps of
    /// a failed one.
    pub final_output: Option<String>,
    pub enabled: bool,
    /// Who created this goal; every step of it runs under this origin
    /// (CRON-ORIGIN). Fixed at creation.
    #[serde(default)]
    pub origin: JobOrigin,
}

/// A single execution step inside a `XinGoal`. Supports lease + checkpoint +
/// heartbeat for crash-safe, long-running work.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XinStep {
    /// UUID v4.
    pub id: String,
    /// FK → xin_goals.id.
    pub goal_id: String,
    /// Client-chosen (or `s{position}`) name, unique within the goal.
    pub key: String,
    /// Display order within the goal (store-assigned, gaps allowed).
    pub position: u32,
    /// Ids of the steps this one waits for, in position order.
    pub depends_on: Vec<String>,
    pub name: String,
    pub description: Option<String>,
    pub status: StepStatus,
    pub execution_mode: ExecutionMode,
    /// AgentSession prompt / Shell command / Internal handler key.
    pub payload: String,
    /// Requested provider (`None`: the goal's default).
    pub provider: Option<String>,
    /// Requested model (`None`: the goal's default).
    pub model: Option<String>,
    /// Worker holding the current lease (format: `prx:{pid}:{host_hash}:{instance}`).
    pub lease_owner: Option<String>,
    /// Monotonic claim generation. Incremented on every successful claim and
    /// unchanged by renewal, so a stale same-owner execution cannot commit.
    #[serde(default)]
    pub lease_epoch: u64,
    /// Lease expiry; once past, any worker may re-claim.
    pub lease_expires_at: Option<DateTime<Utc>>,
    /// Most recent heartbeat (liveness signal).
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    /// Structured progress snapshot (JSON); replayed on crash recovery.
    pub checkpoint_json: Option<String>,
    /// Per-step lease TTL override in seconds (0 = per-mode default).
    pub lease_ttl_secs: u64,
    /// Failed attempts since the last reset.
    pub attempts: u32,
    /// Attempts after which a failure is terminal (`None`: unlimited).
    pub max_attempts: Option<u32>,
    /// First retry wait in seconds (`None`: `[xin] step_retry_backoff_secs`).
    pub retry_backoff_secs: Option<u64>,
    /// Not claimable before this instant (retry backoff).
    pub not_before: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub last_output: Option<String>,
    pub approval_grant_json: Option<String>,
}

/// Input for creating a new step (see [`NewXinGoal`]).
#[derive(Debug, Clone)]
pub struct NewXinStep {
    /// Key unique within the goal (`^[a-z0-9][a-z0-9_-]{0,63}$`); `None`
    /// assigns `s{position}`.
    pub key: Option<String>,
    /// Keys of the steps this one waits for. `None` depends on the step
    /// created just before it; `Some(vec![])` depends on nothing.
    pub depends_on: Option<Vec<String>>,
    pub name: String,
    pub description: Option<String>,
    pub execution_mode: ExecutionMode,
    pub payload: String,
    /// Attempts after which a failure is terminal (`None`: unlimited).
    pub max_attempts: Option<u32>,
    /// First retry wait in seconds (`None`: the configured default).
    pub retry_backoff_secs: Option<u64>,
    /// Requested provider (`None`: the goal's default).
    pub provider: Option<String>,
    /// Requested model (`None`: the goal's default).
    pub model: Option<String>,
    pub approval_grant_json: Option<String>,
    /// Lease TTL in seconds; 0 = use the per-mode default.
    pub lease_ttl_secs: u64,
}

/// Input for creating a new goal with an optional initial set of steps.
#[derive(Debug, Clone)]
pub struct NewXinGoal {
    pub owner_id: Option<String>,
    pub topic_id: Option<String>,
    pub parent_task_id: Option<String>,
    pub source_message_event_id: Option<String>,
    /// Session and run that created the goal (attribution only).
    pub origin_link: XinWorkLink,
    pub name: String,
    pub description: Option<String>,
    pub kind: TaskKind,
    pub priority: TaskPriority,
    /// Where the goal's result is surfaced to the owner.
    pub deliver: crate::cron::ScheduledDeliver,
    /// Provider and model of steps that name none (`None`: config default).
    pub default_provider: Option<String>,
    pub default_model: Option<String>,
    /// Initial steps with their dependencies; more may be added later via
    /// `add_step`.
    pub initial_steps: Vec<NewXinStep>,
}

/// One claimed attempt of a goal step (`xin_step_runs`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XinStepRun {
    pub id: i64,
    pub step_id: String,
    pub goal_id: String,
    pub lease_epoch: u64,
    /// `xin:{step_id}:{epoch}`.
    pub run_id: String,
    /// `xin:goal:{goal_id}:{step_id}`.
    pub session_key: String,
    /// Provider and model requested at the start of the attempt.
    pub provider: Option<String>,
    pub model: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    /// `running`, `completed`, `failed`, `lost` or `cancelled`.
    pub status: String,
    pub duration_ms: Option<i64>,
    /// Redacted output, first 400 characters.
    pub output_excerpt: Option<String>,
}

/// Default lease TTL (seconds) by execution mode (d09 §7).
pub const fn default_lease_ttl_secs(mode: &ExecutionMode) -> u64 {
    match mode {
        ExecutionMode::AgentSession => 1800,
        ExecutionMode::Shell => 300,
        ExecutionMode::Internal => 60,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_status_roundtrip() {
        for status in [
            TaskStatus::Pending,
            TaskStatus::Running,
            TaskStatus::Completed,
            TaskStatus::Failed,
            TaskStatus::Stale,
            TaskStatus::Cancelled,
        ] {
            assert_eq!(TaskStatus::from_str_lossy(status.as_str()), status);
        }
    }

    #[test]
    fn task_priority_ordering() {
        assert!(TaskPriority::Low < TaskPriority::Normal);
        assert!(TaskPriority::Normal < TaskPriority::High);
        assert!(TaskPriority::High < TaskPriority::Critical);
    }

    #[test]
    fn task_priority_roundtrip() {
        for p in [
            TaskPriority::Low,
            TaskPriority::Normal,
            TaskPriority::High,
            TaskPriority::Critical,
        ] {
            assert_eq!(TaskPriority::from_i32(p.as_i32()), p);
        }
    }

    #[test]
    fn execution_mode_roundtrip() {
        for mode in [
            ExecutionMode::Internal,
            ExecutionMode::AgentSession,
            ExecutionMode::Shell,
        ] {
            assert_eq!(ExecutionMode::from_str_lossy(mode.as_str()), mode);
        }
    }

    #[test]
    fn task_kind_roundtrip() {
        for kind in [TaskKind::System, TaskKind::User] {
            assert_eq!(TaskKind::from_str_lossy(kind.as_str()), kind);
        }
    }

    #[test]
    fn goal_status_roundtrip() {
        for status in [
            GoalStatus::Pending,
            GoalStatus::Running,
            GoalStatus::Completed,
            GoalStatus::Failed,
            GoalStatus::Cancelled,
        ] {
            assert_eq!(GoalStatus::from_str_lossy(status.as_str()), status);
        }
    }

    #[test]
    fn step_status_roundtrip() {
        for status in [
            StepStatus::Pending,
            StepStatus::Claimed,
            StepStatus::Running,
            StepStatus::Completed,
            StepStatus::Failed,
            StepStatus::Skipped,
            StepStatus::Stale,
        ] {
            assert_eq!(StepStatus::from_str_lossy(status.as_str()), status);
        }
    }

    #[test]
    fn default_lease_ttl_by_mode() {
        assert_eq!(default_lease_ttl_secs(&ExecutionMode::AgentSession), 1800);
        assert_eq!(default_lease_ttl_secs(&ExecutionMode::Shell), 300);
        assert_eq!(default_lease_ttl_secs(&ExecutionMode::Internal), 60);
    }
}
