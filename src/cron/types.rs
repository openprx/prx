//! Domain models, schedule specifications, lease claims, and lineage records for Cron jobs.

use chrono::{DateTime, Utc};

pub use crate::tools::execution::JobOrigin;

type Text = std::string::String;
type OptText = core::option::Option<std::string::String>;
type Flag = core::primitive::bool;
type UtcInstant = DateTime<Utc>;

mod definitions {
    use super::{Flag, JobOrigin, OptText, Text, UtcInstant};
    use serde::{Deserialize, Serialize};

    /// Execution mode of a persisted cron job (`shell` command vs `agent` prompt turn).
    #[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
    #[cfg_attr(all(), serde(rename_all = "lowercase"))]
    pub enum ExecutionKind {
        #[serde(rename = "shell")]
        r#Shell,
        #[serde(rename = "agent")]
        r#Agent,
    }

    impl Default for ExecutionKind {
        fn default() -> Self {
            Self::Shell // default shell execution
        }
    }

    impl ExecutionKind {
        pub(crate) const fn as_str(&'_ self) -> &'static str {
            if matches!(self, Self::Agent) { "agent" } else { "shell" }
        }

        pub(crate) const fn parse(stored: &'_ str) -> Self {
            if stored.eq_ignore_ascii_case("agent") {
                return Self::Agent;
            }
            Self::Shell
        }
    }

    /// Conversation session scope targeted by an agent cron job.
    #[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
    #[cfg_attr(all(), serde(rename_all = "lowercase"))]
    pub enum TargetSessionScope {
        #[serde(rename = "isolated")]
        r#Isolated,
        #[serde(rename = "main")]
        r#Main,
    }

    impl Default for TargetSessionScope {
        fn default() -> Self {
            Self::Isolated // default isolated session
        }
    }

    impl TargetSessionScope {
        pub(crate) const fn as_str(&'_ self) -> &'static str {
            if matches!(self, Self::Main) { "main" } else { "isolated" }
        }

        pub(crate) const fn parse(stored: &'_ str) -> Self {
            if stored.eq_ignore_ascii_case("main") {
                return Self::Main;
            }
            Self::Isolated
        }
    }

    /// How a scheduled run treats prior turns of its own session.
    #[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
    #[cfg_attr(all(), serde(rename_all = "lowercase"))]
    pub enum ScheduledContext {
        /// Replay earlier turns of the job's or task's session (default).
        #[default]
        Task,
        /// Start every run without earlier turns.
        Fresh,
    }

    impl ScheduledContext {
        pub(crate) const fn as_str(self) -> &'static str {
            match self {
                Self::Task => "task",
                Self::Fresh => "fresh",
            }
        }

        pub(crate) const fn parse(raw: &str) -> Self {
            if raw.eq_ignore_ascii_case("fresh") {
                Self::Fresh
            } else {
                Self::Task
            }
        }
    }

    /// Where a finished scheduled run's result is surfaced to the owner.
    #[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
    #[cfg_attr(all(), serde(rename_all = "lowercase"))]
    pub enum ScheduledDeliver {
        /// A one-line notice at the owner's next interactive turn (default).
        #[default]
        Note,
        /// A real message into the creating session.
        Message,
        /// No notice and no result row.
        None,
    }

    impl ScheduledDeliver {
        pub(crate) const fn as_str(self) -> &'static str {
            match self {
                Self::Note => "note",
                Self::Message => "message",
                Self::None => "none",
            }
        }

        /// Unknown stored values read as the default, `note`.
        pub(crate) const fn parse(raw: &str) -> Self {
            if raw.eq_ignore_ascii_case("message") {
                Self::Message
            } else if raw.eq_ignore_ascii_case("none") {
                Self::None
            } else {
                Self::Note
            }
        }
    }

    /// Trigger cadence specification for a scheduled cron job.
    #[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
    #[cfg_attr(all(), serde(tag = "kind", rename_all = "lowercase"))]
    pub enum TriggerSchedule {
        #[serde(rename = "cron")]
        r#Cron {
            expr: Text,
            #[cfg_attr(all(), serde(default))]
            tz: OptText,
        },
        #[serde(rename = "at")]
        r#At { at: UtcInstant },
        #[serde(rename = "every")]
        r#Every { every_ms: core::primitive::u64 },
    }

    /// Terminal lifecycle outcome recorded for a completed one-shot `Schedule::At` job.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum CronJobTerminalState {
        Succeeded,
        Failed,
    }

    impl CronJobTerminalState {
        pub(crate) const fn as_str(self) -> &'static str {
            match self {
                Self::Succeeded => "succeeded",
                Self::Failed => "failed",
            }
        }

        pub(crate) fn parse(raw: &str) -> anyhow::Result<Self> {
            match raw {
                "succeeded" => Ok(Self::Succeeded),
                "failed" => Ok(Self::Failed),
                other => anyhow::bail!("Invalid cron terminal state: {other}"),
            }
        }
    }

    const fn best_effort_default() -> Flag {
        true
    }

    /// Outbound channel-announcement settings attached to a scheduled job.
    #[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
    pub struct AnnouncementConfig {
        #[cfg_attr(all(), serde(default))]
        pub mode: Text,
        #[cfg_attr(all(), serde(default))]
        pub channel: OptText,
        #[cfg_attr(all(), serde(default))]
        pub to: OptText,
        #[cfg_attr(all(), serde(default = "best_effort_default"))]
        pub best_effort: Flag,
    }

    impl Default for AnnouncementConfig {
        fn r#default() -> Self {
            let (mode, channel, to, best_effort) = (Text::from("none"), None, None, true);
            Self {
                mode,
                channel,
                to,
                best_effort,
            }
        }
    }

    /// The principal an `announce` delivery is authorized as.
    ///
    /// Captured from the runtime-injected trusted scope (`_prx_scope`, guarded
    /// by `_prx_scope_vouched`) at creation or delivery-rewrite time. Unset axes
    /// degrade to [`Self::UNKNOWN`] so an unattributed row never widens outbound
    /// channel authorization.
    #[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
    pub struct DeliveryPrincipal {
        #[cfg_attr(all(), serde(default))]
        pub sender: OptText,
        #[cfg_attr(all(), serde(default))]
        pub channel: OptText,
        #[cfg_attr(all(), serde(default))]
        pub chat_type: OptText,
    }

    impl DeliveryPrincipal {
        /// What every unset axis of an identity-less job resolves to.
        ///
        /// MUTATION GUARD: must stay distinct from any real channel, sender, or
        /// chat type so missing identity never satisfies `src == dst`.
        pub const UNKNOWN: &'static str = "unknown";

        /// Build the principal a creating turn's trusted scope describes.
        #[must_use]
        pub const fn new(sender: OptText, channel: OptText, chat_type: OptText) -> Self {
            Self {
                sender,
                channel,
                chat_type,
            }
        }

        /// The authorizing sender, or [`Self::UNKNOWN`] when the job carries none.
        #[must_use]
        pub fn sender(&self) -> &str {
            Self::field(self.sender.as_deref())
        }

        /// The channel the creating turn was anchored to, or [`Self::UNKNOWN`].
        #[must_use]
        pub fn channel(&self) -> &str {
            Self::field(self.channel.as_deref())
        }

        /// The creating turn's chat type, or [`Self::UNKNOWN`].
        #[must_use]
        pub fn chat_type(&self) -> &str {
            Self::field(self.chat_type.as_deref())
        }

        /// Whether no axis of this principal is known.
        #[must_use]
        pub const fn is_anonymous(&self) -> bool {
            self.sender.is_none() && self.channel.is_none() && self.chat_type.is_none()
        }

        fn field(value: Option<&str>) -> &str {
            value
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(Self::UNKNOWN)
        }
    }

    /// Fencing handle for one scheduler execution attempt.
    ///
    /// Authoritative only while the matching database lease remains unexpired.
    #[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
    pub struct CronClaim {
        pub worker_id: Text,
        pub attempt_id: Text,
        pub claimed_at: UtcInstant,
        pub expires_at: UtcInstant,
    }

    /// Persisted cron job definition and live execution/lease metadata.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct PersistedCronJob {
        pub id: Text,
        pub owner_id: OptText,
        pub topic_id: OptText,
        pub parent_task_id: OptText,
        pub source_message_event_id: OptText,
        pub expression: Text,
        pub schedule: TriggerSchedule,
        pub command: Text,
        pub prompt: OptText,
        pub name: OptText,
        pub job_type: ExecutionKind,
        pub session_target: TargetSessionScope,
        pub model: OptText,
        pub enabled: Flag,
        pub delivery: AnnouncementConfig,
        pub delete_after_run: Flag,
        pub created_at: UtcInstant,
        pub next_run: UtcInstant,
        pub last_run: core::option::Option<UtcInstant>,
        pub last_status: OptText,
        pub last_output: OptText,
        #[cfg_attr(all(), serde(default))]
        pub claim: core::option::Option<CronClaim>,
        #[cfg_attr(all(), serde(default))]
        pub terminal_state: core::option::Option<CronJobTerminalState>,
        pub approval_grant_json: OptText,
        #[cfg_attr(all(), serde(default))]
        pub delivery_principal: DeliveryPrincipal,
        #[cfg_attr(all(), serde(default))]
        pub origin: JobOrigin,
        #[cfg_attr(all(), serde(default))]
        pub context: ScheduledContext,
        #[cfg_attr(all(), serde(default))]
        pub deliver: ScheduledDeliver,
    }

    /// Surface that authored or last rewrote a cron job's executable payload.
    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub enum JobCreator {
        /// Direct operator action (`prx cron`, authenticated operator gateway write, or `mark-operator`).
        OperatorCli,
        /// Agent tool invocation or legacy row without a recorded creator.
        #[default]
        AgentTool,
    }

    impl JobCreator {
        /// Stored database spelling.
        #[must_use]
        pub const fn as_str(self) -> &'static str {
            match self {
                Self::OperatorCli => "operator_cli",
                Self::AgentTool => "agent_tool",
            }
        }

        /// Decode a stored database column; everything except `operator_cli` maps to `AgentTool`.
        #[must_use]
        pub fn from_stored(value: Option<&str>) -> Self {
            if value == Some("operator_cli") {
                Self::OperatorCli
            } else {
                Self::AgentTool
            }
        }
    }

    /// Lineage and authority metadata captured when inserting a new cron job.
    #[derive(Clone, Debug, Default)]
    pub struct CronJobLineage {
        pub owner_id: OptText,
        pub topic_id: OptText,
        pub parent_task_id: OptText,
        pub source_message_event_id: OptText,
        pub delivery_principal: DeliveryPrincipal,
        pub origin: JobOrigin,
        pub created_via: JobCreator,
        pub creator: crate::security::agent_level::CreatorStamp,
        pub context: ScheduledContext,
        pub deliver: ScheduledDeliver,
    }

    /// Historical execution record for a single cron attempt.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct RecordedCronRun {
        pub id: core::primitive::i64,
        pub job_id: Text,
        pub started_at: UtcInstant,
        pub finished_at: UtcInstant,
        pub status: Text,
        pub output: OptText,
        pub duration_ms: core::option::Option<core::primitive::i64>,
        pub attempt_id: OptText,
        pub worker_id: OptText,
    }

    /// Lifecycle audit event emitted onto `cron_job_events` and mirrored to `memory_events`.
    #[derive(Clone, Debug, Deserialize, Serialize)]
    pub struct CronJobEvent {
        pub id: core::primitive::i64,
        pub event_id: Text,
        pub job_id: Text,
        pub workspace_id: Text,
        pub owner_id: OptText,
        pub topic_id: OptText,
        pub parent_task_id: OptText,
        pub source_message_event_id: OptText,
        pub event_type: Text,
        pub status: OptText,
        pub payload_json: OptText,
        pub created_at: UtcInstant,
    }

    /// Partial update payload applied to an existing [`PersistedCronJob`].
    #[derive(Clone, Debug, Default, Deserialize, Serialize)]
    pub struct MutableCronJobPatch {
        pub schedule: core::option::Option<TriggerSchedule>,
        pub command: OptText,
        pub prompt: OptText,
        pub name: OptText,
        pub enabled: core::option::Option<Flag>,
        pub delivery: core::option::Option<AnnouncementConfig>,
        pub model: OptText,
        pub session_target: core::option::Option<TargetSessionScope>,
        pub delete_after_run: core::option::Option<Flag>,
        pub context: core::option::Option<ScheduledContext>,
        pub deliver: core::option::Option<ScheduledDeliver>,
        #[serde(skip)]
        pub approval_grant_json: OptText,
        #[serde(skip)]
        pub delivery_principal: core::option::Option<DeliveryPrincipal>,
        #[serde(skip)]
        pub created_via: core::option::Option<JobCreator>,
        #[serde(skip)]
        pub creator: core::option::Option<crate::security::agent_level::CreatorStamp>,
    }
}

pub use self::definitions::{
    AnnouncementConfig as DeliveryConfig, CronClaim, CronJobEvent, CronJobLineage, CronJobTerminalState,
    DeliveryPrincipal, ExecutionKind as JobType, JobCreator, MutableCronJobPatch as CronJobPatch,
    PersistedCronJob as CronJob, RecordedCronRun as CronRun, ScheduledContext, ScheduledDeliver,
    TargetSessionScope as SessionTarget, TriggerSchedule as Schedule,
};
