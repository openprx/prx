#![warn(clippy::pedantic, clippy::all)]
#![allow(clippy::assigning_clones, clippy::bool_to_int_with_if, clippy::new_without_default)]
#![allow(clippy::case_sensitive_file_extension_comparisons, clippy::cast_possible_wrap)]
#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_lossless)]
#![allow(clippy::cast_precision_loss, clippy::unnecessary_cast, clippy::collapsible_if)]
#![allow(clippy::default_trait_access, clippy::derivable_impls, clippy::doc_markdown)]
#![allow(clippy::doc_link_with_quotes, clippy::enum_variant_names, clippy::float_cmp)]
#![allow(clippy::field_reassign_with_default, clippy::format_collect)]
#![allow(clippy::format_push_string, clippy::get_first, clippy::ignored_unit_patterns)]
#![allow(clippy::implicit_clone, clippy::if_not_else, clippy::items_after_test_module)]
#![allow(clippy::items_after_statements, clippy::large_futures, clippy::large_stack_frames)]
#![allow(clippy::map_unwrap_or, clippy::manual_contains, clippy::manual_let_else)]
#![allow(clippy::manual_is_multiple_of, clippy::manual_pattern_char_comparison)]
#![allow(clippy::manual_string_new, clippy::match_same_arms)]
#![allow(clippy::match_wildcard_for_single_variants, clippy::missing_errors_doc)]
#![allow(clippy::missing_panics_doc, clippy::module_name_repetitions)]
#![allow(clippy::must_use_candidate, clippy::needless_borrow)]
#![allow(clippy::needless_borrows_for_generic_args, clippy::needless_continue)]
#![allow(clippy::needless_lifetimes, clippy::needless_return)]
#![allow(clippy::needless_pass_by_value, clippy::needless_raw_string_hashes)]
#![allow(clippy::needless_update, clippy::overly_complex_bool_expr)]
#![allow(clippy::question_mark, clippy::ref_option, clippy::redundant_closure)]
#![allow(clippy::redundant_closure_for_method_calls, clippy::return_self_not_must_use)]
#![allow(clippy::semicolon_if_nothing_returned, clippy::similar_names)]
#![allow(clippy::single_match_else, clippy::should_implement_trait)]
#![allow(clippy::struct_excessive_bools, clippy::struct_field_names)]
#![allow(clippy::too_many_arguments, clippy::too_many_lines, clippy::type_complexity)]
#![allow(clippy::uninlined_format_args, clippy::unwrap_or_default, clippy::unused_self)]
#![allow(clippy::bind_instead_of_map, clippy::clone_on_copy, clippy::comparison_chain)]
#![allow(clippy::elidable_lifetime_names, clippy::assertions_on_constants)]
#![allow(clippy::unnecessary_semicolon, clippy::unnecessary_lazy_evaluations)]
#![allow(clippy::unnecessary_literal_bound, clippy::unnecessary_map_or)]
#![allow(clippy::unnecessary_wraps, clippy::excessive_nesting)]
#![allow(clippy::single_option_map, clippy::trait_duplication_in_bounds)]
#![allow(clippy::too_long_first_doc_paragraph)]

/// Identifying user agent on provider auth and API requests.
pub const PRX_USER_AGENT: &str = concat!("prx/", env!("CARGO_PKG_VERSION"));

/// HTTP client that sends [`PRX_USER_AGENT`] on every request.
pub fn prx_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(PRX_USER_AGENT)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Blocking HTTP client that sends [`PRX_USER_AGENT`] on every request.
pub fn prx_blocking_http_client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .user_agent(PRX_USER_AGENT)
        .build()
        .unwrap_or_else(|_| reqwest::blocking::Client::new())
}

pub mod acl;
pub mod agent;
pub mod approval;
pub mod auth;
pub mod browser_live;
pub mod capability;
pub mod channels;
#[allow(private_interfaces)]
pub mod chat;
pub mod cli_tracing;
pub mod compliance;
pub mod config;
pub(crate) mod context;
pub mod cost;
pub mod cron;
pub mod daemon;
pub mod decision_engine;
pub mod decision_engine_cli;
pub mod doctor;
pub mod evolution_cli;
pub mod fitness_cli;
pub mod gateway;
pub(crate) mod health;
pub mod heartbeat;
pub(crate) mod hooks;
pub mod i18n;
pub mod identity;
pub mod initialization;
pub mod integrations;
pub mod llm;
pub(crate) mod markdown;
pub mod media;
pub mod memory;
pub mod messaging;
pub mod migration;
pub(crate) mod multimodal;
pub mod nodes;
pub mod observability;
pub mod platform;
#[cfg(feature = "wasm-plugins")]
pub mod plugins;
pub mod providers;
pub mod recovery;
pub mod research;
pub mod router;
pub mod runtime;
pub mod schema_migration;
pub mod security;
pub mod self_system;
pub mod service;
pub mod session_worker;
pub mod skills;
pub mod skydive;
pub(crate) mod tokens;
pub mod tools;
pub mod tunnel;
pub mod ui_theme;
pub(crate) mod util;
pub mod webhook;
pub(crate) mod xin;

pub use self::config::Config;
pub use self::cron::CronChatHost;
pub use self::hooks::HookManager;
pub use self::security::pairing::{PairingGuard, constant_time_eq};
pub use self::security::policy::{AutonomyLevel, SecurityPolicy};
pub use self::xin::handle_command as handle_xin_command;
pub use self::xin::runner::{XinChatHost, XinHostReport};

/// Subscriber stack wrapped by the reloadable chat tracing layer.
pub type ChatSubscriber =
    tracing_subscriber::layer::Layered<tracing_subscriber::EnvFilter, tracing_subscriber::Registry>;
/// Type-erased tracing writer used while chat takes ownership of the terminal.
pub type ChatWriter = tracing_subscriber::fmt::writer::BoxMakeWriter;
/// Reloadable formatting layer shared by the binary bootstrap and chat runtime.
pub type ChatFmtLayer = tracing_subscriber::fmt::Layer<
    ChatSubscriber,
    tracing_subscriber::fmt::format::DefaultFields,
    tracing_subscriber::fmt::format::Format<tracing_subscriber::fmt::format::Full>,
    ChatWriter,
>;
/// Single process-global tracing reload registry shared by lib and bin.
pub static CHAT_TRACING_RELOAD: std::sync::OnceLock<tracing_subscriber::reload::Handle<ChatFmtLayer, ChatSubscriber>> =
    std::sync::OnceLock::new();

mod cli_subcommands {
    use clap::Subcommand;
    use serde::{Deserialize, Serialize};

    type Text = std::string::String;
    type FsPath = std::path::PathBuf;
    type Millis = core::primitive::u64;

    /// OS background daemon unit installation and lifecycle operations.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum ServiceCommands {
        /// Register and enable the OS service definition for automatic startup.
        Install {
            /// Explicitly install for the current OS user
            #[clap(long)]
            user: bool,
            /// Accept non-interactive installation
            #[clap(long)]
            yes: bool,
            /// Print the unit that would be installed and change nothing
            #[clap(long)]
            dry_run: bool,
        },
        /// Launch the registered background daemon service.
        Start, // start unit
        /// Halt the running background daemon service.
        Stop, // stop unit
        /// Cycle the daemon service so updated configuration takes effect.
        Restart, // restart unit
        /// Query active state of the registered daemon service.
        Status, // inspect unit
        /// Deregister and delete the OS daemon service definition.
        Uninstall, // remove unit
    }

    /// OS-level permissions and interactive GUI session subcommands.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum PermissionsCommands {
        /// Inspect OS session posture and permission readiness
        Status {
            /// Output machine-readable JSON
            #[clap(long)]
            json: bool,
        },
        /// Open the official OS Settings page for a whitelisted permission target
        Open {
            /// Target capability (accessibility, screen-recording, full-disk-access, automation, developer-mode)
            target: Text,
        },
    }

    /// External project discovery, trust inspection, confirmation, and revocation subcommands.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum ProjectCommands {
        /// Inspect project detection and trust posture for the current or specified directory
        Status {
            /// Optional project directory to inspect (defaults to current working directory)
            #[clap(long)]
            workdir: Option<FsPath>,
            /// Output machine-readable JSON
            #[clap(long)]
            json: bool,
        },
        /// List personal workspace and all registered projects with trust status
        List {
            /// Output machine-readable JSON
            #[clap(long)]
            json: bool,
        },
        /// Explicitly confirm trust for an external project directory
        Trust {
            /// Project directory path (defaults to current working directory)
            path: Option<FsPath>,
        },
        /// Revoke trust for a registered project by project ID (`proj-...`) or directory path
        Revoke {
            /// Project ID (`proj-...`) or directory path
            target: Text,
        },
    }

    /// Messaging channel inspection, runtime launch, and allowlist administration.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum ChannelCommands {
        /// Display configured messaging adapters.
        List, // list channels
        /// Run all configured messaging adapters in the foreground.
        Start, // launch channels
        /// Probe connectivity and credentials across configured channels.
        Doctor, // diagnose channels
        /// Register a channel entry from a type key and JSON payload.
        #[serde(rename = "Add")]
        #[clap(name = "add")]
        r#Add {
            /// Adapter type identifier.
            channel_type: Text,
            /// Serialized adapter configuration JSON.
            config: Text,
        },
        /// Delete a configured channel section by identifier.
        #[serde(rename = "Remove")]
        #[clap(name = "remove")]
        r#Remove {
            /// Adapter identifier to remove.
            name: Text,
        },
        /// Authorize a Telegram handle or numeric user ID on the channel allowlist.
        #[serde(rename = "BindTelegram")]
        #[clap(name = "bind-telegram")]
        r#BindTelegram {
            /// Handle (without leading `@`) or numeric Telegram user identifier.
            identity: Text,
        },
    }

    /// Workspace skill installation, synchronization, and lifecycle administration.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum SkillCommands {
        /// Enumerate installed workspace and bundled skills.
        List, // list skills
        /// Explicitly synchronize enabled community skill repositories
        Sync,
        /// Add a skill bundle from a Git repository URL or local directory.
        #[serde(rename = "Install")]
        #[clap(name = "install")]
        r#Install {
            /// Remote Git URL (HTTPS/SSH) or local filesystem directory.
            source: Text,
        },
        /// Update an installed remote skill, or revalidate a linked local skill
        Update {
            /// Skill identifier.
            name: Text,
        },
        /// Repair a broken installed skill: normalise recoverable manifest problems or restore a Git-installed skill from its source
        Repair {
            /// Skill identifier.
            name: Text,
        },
        /// Enable an installed workspace skill
        Enable {
            /// Skill identifier.
            name: Text,
        },
        /// Disable an installed workspace skill without deleting it
        Disable {
            /// Skill identifier.
            name: Text,
        },
        /// Uninstall a workspace skill bundle.
        #[serde(rename = "Remove")]
        #[clap(name = "remove")]
        r#Remove {
            /// Skill identifier to delete.
            name: Text,
        },
        /// Inspect and operate the skill lifecycle (`[skills_lifecycle]`)
        Lifecycle {
            #[command(subcommand)]
            command: SkillLifecycleCommands,
        },
    }

    /// Individual bounded experiment operations, under the existing lifecycle policy.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum SkillExperimentCommands {
        /// Crate-controlled preregistered V01 trials; no qualification or publication.
        Study {
            #[command(subcommand)]
            command: SkillExperimentStudyCommands,
        },
        /// Typed product flow: exact final publication, annotation and honest status.
        Product {
            #[command(subcommand)]
            command: SkillExperimentProductCommands,
        },
        /// Compile one bounded general/domain/compose cycle, without model work.
        PlanCycle { source: Text },
        /// Run or continue a complete admitted plan without replaying uncertain work.
        RunPlan { source: Text },
        /// Resolve authoritative pins in a spec file without starting model or tool work.
        Plan { source: Text },
        /// Freeze a fully pinned specification in the owner store.
        Admit { source: Text },
        /// Inspect immutable plan, usage liabilities and stage records.
        Inspect { id: Text, digest: Text },
        /// Prevent further stage work; in-flight liabilities remain accounted.
        Cancel { id: Text, digest: Text },
        /// Reconcile interrupted handoffs conservatively, without retrying effects.
        Recover { id: Text, digest: Text },
        /// Execute exactly one frozen stage using the supplied operation JSON.
        Run {
            id: Text,
            digest: Text,
            stage: Text,
            source: Text,
        },
    }

    /// Local V01 transport over the admitted study owner, never a direct executor.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum SkillExperimentStudyCommands {
        Plan { source: Text },
        Admit { source: Text },
        Run { id: Text, digest: Text, study_digest: Text },
        Inspect { id: Text, digest: Text, study_digest: Text },
        Report { id: Text, digest: Text, study_digest: Text },
        Export { id: Text, digest: Text, study_digest: Text },
    }

    /// Explicit local operator inputs; files contain intent and pins, never grants.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum SkillExperimentProductCommands {
        /// Discover bounded candidate skill/pattern IDs; does not grant eligibility.
        Catalog {
            #[clap(long)]
            after_skill: Option<Text>,
        },
        /// Plan one complete cycle without model/tool execution.
        Plan { source: Text },
        /// Admit the complete typed plan, including all exact operation hashes.
        Admit { source: Text },
        /// Run or safely continue an already admitted complete plan.
        Run { source: Text },
        /// Inspect owner records without recovery, repair or model work.
        Inspect { id: Text, digest: Text },
        /// Persist cancel intent; cleanup and termination remain separate observations.
        Cancel { id: Text, digest: Text },
        /// Reconcile only the existing experiment; never retry uncertain effects.
        Recover { id: Text, digest: Text },
        /// Review the exact final expectation with the existing source reviewer.
        Review { source: Text },
        /// Publish the sealed exact final or return its original Committed transaction.
        Publish { source: Text },
        /// Annotate one authentic already-Committed publication; never publish.
        Annotate { source: Text },
        /// Query eligible lessons using actual current owner/model/policy pins.
        QueryLessons { source: Text },
        /// Roll back this experiment's skill through the original generation-CAS owner.
        Rollback { source: Text },
        /// Set monotonic flags on an exact owner/experiment adoption reference.
        SetAdoptionStatus { source: Text },
    }

    /// Skill lifecycle subcommands. Every mutation goes through the lifecycle
    /// service under the `[skills_lifecycle]` settings.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum SkillLifecycleCommands {
        /// Operate a frozen bounded instruction experiment. Scheduling is explicit.
        Experiment {
            #[command(subcommand)]
            command: SkillExperimentCommands,
        },
        /// Validate a frozen evaluation suite and print its canonical digest.
        SuiteDigest { source: Text },
        /// Install a suite whose digest is already registered by operator configuration.
        InstallSuite { source: Text },
        /// Synthesize a deterministic FrozenSuite (3 validation + 3 holdout cases) for a skill,
        /// optionally registering its digest in config.toml and installing it into the store.
        BootstrapSuite {
            /// Skill id to generate a suite for
            #[clap(long)]
            skill: Text,
            /// Destination JSON file path (defaults to `<workspace>/self/suites/<skill>.json`)
            #[clap(long)]
            out: Option<Text>,
            /// Register `(skill_id, suite_digest)` in `[skills_lifecycle.suites]` and install immediately
            #[clap(long)]
            register: bool,
        },
        /// Review candidate source deterministically without publishing it.
        Review { proposal_id: Text },
        /// Run paired validation and holdout through the real agent, then record the gate.
        /// Publication remains a separate command.
        Evaluate { proposal_id: Text },

        /// Generate a private script draft from an operator-supplied skill template
        ProposeScript {
            /// Template directory with a declared script tool
            source: Text,
            /// Exact bundle-relative script path already declared by the template
            #[clap(long)]
            script: Text,
            /// Desired behavior, treated as untrusted generation input
            #[clap(long)]
            instructions: Text,
        },
        /// Import a complete executable bundle after reviewing its exact hash
        ImportExecutable {
            source: Text,
            #[clap(long)]
            reviewed: Text,
        },
        /// Synthesize an SL11 executable skill bundle from a MissingSkill pattern inside an isolated
        /// `xin/coord` worktree, verify it via real-runtime `qa_gate`, and stage or publish it
        SynthesizeExecutable {
            /// Specific `MissingSkill` pattern id (picks next unsynthesized eligible pattern when omitted)
            #[clap(long)]
            pattern: Option<Text>,
            /// Optional target skill directory slug (`[a-z0-9][a-z0-9_-]{0,39}`)
            #[clap(long)]
            skill: Option<Text>,
            /// Bundle kind to synthesize (`script`, `multi-file`, or local stdio `mcp`)
            #[clap(long, value_enum, default_value_t = L3BundleKindArg::Script)]
            kind: L3BundleKindArg,
            /// Publish immediately after `qa_gate` passes (requires `mode = "auto"` and `SideEffectGate`)
            #[clap(long)]
            publish: bool,
        },
        /// Run one complete scheduled lifecycle automation pass (suite sync, consolidation,
        /// source review, paired evaluation, gating, auto-publish and regression check).
        Tick,
        /// Show the lifecycle mode, policy, proposal counts and startup recovery
        Status,
        /// List proposals, oldest first
        List {
            /// Only the proposals of this skill id
            #[clap(long)]
            skill: Option<Text>,
        },
        /// Show one proposal
        Inspect {
            /// Proposal id
            proposal_id: Text,
        },
        /// Publish an eligible non-experiment proposal (H2 uses experiment product publish)
        Publish {
            /// Proposal id
            proposal_id: Text,
        },
        /// Cancel a proposal that has not been published
        Cancel {
            /// Proposal id
            proposal_id: Text,
            /// Why it is cancelled
            #[clap(long)]
            reason: Option<Text>,
        },
        /// Re-activate an earlier revision (needs `mode = "auto"` and a valid policy)
        Rollback {
            /// Skill id
            #[clap(long)]
            skill: Text,
            /// Revision id to re-activate
            #[clap(long)]
            revision: Text,
            /// Active generation you observed
            #[clap(long)]
            expected_generation: u64,
        },
        /// Close an authorized proposal stuck on a transaction conflict, without publishing
        ForceClose {
            /// Proposal id
            proposal_id: Text,
            /// Why it is closed (recorded on the proposal)
            #[clap(long)]
            reason: Text,
            /// Final state
            #[clap(long = "as", value_enum, default_value = "failed")]
            outcome: ForceCloseArg,
        },
    }

    /// Final state of a force-closed proposal.
    #[derive(Copy, Clone, Debug, Eq, PartialEq, clap::ValueEnum, Serialize, Deserialize)]
    pub enum ForceCloseArg {
        Failed,
        Stale,
    }

    /// Database schema ledger inspection and legacy OpenClaw memory import operations.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum MigrateCommands {
        /// Show schema migration status for the memory database
        Status,
        /// Verify applied schema migration checksums
        Verify,
        /// Preview pending schema migrations without writing
        DryRun,
        /// Plan migrations up to a target version (dry-run diff, writes nothing)
        Plan {
            /// Known numeric backend migration version to plan through (inclusive).
            /// Pending migrations above this version are excluded.
            #[clap(long)]
            target_version: Text,
        },
        /// Deprecated compatibility command; never writes a synthetic baseline
        Baseline,
        /// Import memory records from a legacy OpenClaw directory into the active workspace.
        #[serde(rename = "Openclaw")]
        #[clap(name = "openclaw")]
        r#Openclaw {
            /// Explicit OpenClaw workspace path (defaults to `~/.openclaw/workspace`).
            #[clap(long)]
            source: Option<FsPath>,

            /// Inspect and count candidate entries without mutating target storage.
            #[clap(long)]
            dry_run: bool, // preview-only mode
        },
    }

    /// Scheduled cron job administration subcommands.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum CronCommands {
        /// Display all registered cron schedules.
        List, // list schedules
        /// Register a recurring cron-expression job.
        #[serde(rename = "Add")]
        #[clap(name = "add")]
        r#Add {
            /// Standard cron schedule expression.
            expression: Text,
            /// Optional IANA time-zone identifier (for example `UTC` or `Asia/Tbilisi`).
            #[clap(long)]
            tz: Option<Text>,
            /// Shell command line, or agent prompt when `--agent` is set.
            command: Text,
            /// Create an agent job; the positional text is its prompt
            #[clap(long)]
            agent: bool,
        },
        /// Schedule a single execution at an explicit RFC 3339 timestamp.
        #[serde(rename = "AddAt")]
        #[clap(name = "add-at")]
        r#AddAt {
            /// Target execution instant formatted as RFC 3339.
            at: Text,
            /// Shell command line to execute.
            command: Text,
        },
        /// Register a fixed-cadence job repeating every `every_ms` milliseconds.
        #[serde(rename = "AddEvery")]
        #[clap(name = "add-every")]
        r#AddEvery {
            /// Cadence duration in milliseconds.
            every_ms: Millis,
            /// Shell command line to execute.
            command: Text,
        },
        /// Schedule a single execution after a relative delay (`"30m"`, `"2h"`, `"1d"`).
        #[serde(rename = "Once")]
        #[clap(name = "once")]
        r#Once {
            /// Relative wait specification prior to execution.
            delay: Text,
            /// Shell command line to execute.
            command: Text,
        },
        /// Delete a scheduled job by identifier.
        #[serde(rename = "Remove")]
        #[clap(name = "remove")]
        r#Remove {
            /// Target job identifier.
            id: Text,
        },
        /// Modify schedule, time-zone, command, or label on an existing job.
        #[serde(rename = "Update")]
        #[clap(name = "update")]
        r#Update {
            /// Target job identifier.
            id: Text,
            /// Replacement cron schedule expression.
            #[clap(long)]
            expression: Option<Text>,
            /// Replacement IANA time-zone identifier.
            #[clap(long)]
            tz: Option<Text>,
            /// Replacement shell command or prompt text.
            #[clap(long)]
            command: Option<Text>,
            /// Replacement human-readable job label.
            #[clap(long)]
            name: Option<Text>,
        },
        /// Mark a scheduled task as the operator's own (created before PRX
        /// recorded who creates jobs): its runs then run as operator work at
        /// Main's autonomy level (a named agent's own level when a named agent
        /// created the job), capped by the caller's level if lower.
        MarkOperator {
            /// Target job identifier.
            id: Text,
        },
        /// Suspend future executions of a scheduled job.
        #[serde(rename = "Pause")]
        #[clap(name = "pause")]
        r#Pause {
            /// Target job identifier.
            id: Text,
        },
        /// Re-enable a previously paused job.
        #[serde(rename = "Resume")]
        #[clap(name = "resume")]
        r#Resume {
            /// Target job identifier.
            id: Text,
        },
    }

    /// Xin autonomous-task subcommands.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum XinCommands {
        /// Show task, goal, and step counts.
        Status,
        /// List legacy and recurring tasks.
        List,
        /// Show one task.
        Get { id: Text },
        /// Add a task.
        Add {
            name: Text,
            payload: Text,
            #[clap(long)]
            description: Option<Text>,
            #[clap(long, default_value = "agent_session", value_parser = ["agent_session", "shell"])]
            execution_mode: Text,
            #[clap(long, default_value = "normal", value_parser = ["low", "normal", "high", "critical"])]
            priority: Text,
            #[clap(long)]
            recurring: bool,
            /// Recurring tasks need an interval of at least 1 second.
            #[clap(long, default_value_t = 0)]
            interval_secs: u64,
            /// `task` replays earlier runs of the task's session; `fresh` starts every run clean.
            #[clap(long, default_value = "task", value_parser = ["task", "fresh"])]
            context: Text,
            /// Where the finished run's result goes.
            #[clap(long, default_value = "note", value_parser = ["note", "message", "none"])]
            deliver: Text,
        },
        /// Mark a task as the operator's own (created before PRX recorded who
        /// creates tasks): its runs then run as operator work at Main's autonomy
        /// level (a named agent's own level when a named agent created the task),
        /// capped by the caller's level if lower.
        MarkOperator { id: Text },
        /// Update editable task fields.
        Update {
            id: Text,
            #[clap(long)]
            name: Option<Text>,
            #[clap(long)]
            description: Option<Text>,
            #[clap(long, value_parser = ["low", "normal", "high", "critical"])]
            priority: Option<Text>,
            #[clap(long)]
            payload: Option<Text>,
            #[clap(long)]
            interval_secs: Option<u64>,
        },
        /// Delete a task and its retained run records.
        Remove { id: Text },
        /// Pause future task scheduling.
        Pause { id: Text },
        /// Resume a paused or cancelled task.
        Resume { id: Text },
        /// Cancel a task and revoke an active execution lease.
        Cancel { id: Text },
        /// Execute a task immediately through the normal runner path.
        Run { id: Text },
        /// Show newest task execution attempts.
        Runs {
            id: Text,
            #[clap(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=50))]
            limit: u32,
        },
        /// Show task or goal lifecycle events.
        Events { id: Text },
        /// Manage durable goals.
        Goals {
            #[command(subcommand)]
            goal_command: XinGoalCommands,
        },
        /// Manage ordered goal steps.
        Steps {
            #[command(subcommand)]
            step_command: XinStepCommands,
        },
    }

    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum XinGoalCommands {
        /// List goals.
        List {
            /// Print JSON instead of a table.
            #[clap(long)]
            json: bool,
        },
        /// Show one goal and its steps.
        Get {
            id: Text,
            #[clap(long)]
            json: bool,
        },
        /// Add a goal, optionally with its steps as a dependency graph.
        Add {
            name: Text,
            #[clap(long)]
            description: Option<Text>,
            #[clap(long, default_value = "normal", value_parser = ["low", "normal", "high", "critical"])]
            priority: Text,
            /// Where the goal's result goes.
            #[clap(long, default_value = "note", value_parser = ["note", "message", "none"])]
            deliver: Text,
            /// JSON array of step objects (`name`, `payload`, and optionally
            /// `key`, `depends_on`, `execution_mode`, `description`,
            /// `max_attempts`, `retry_backoff_secs`, `provider`, `model`,
            /// `lease_ttl_secs`), the same items as the `xin` tool's `steps`.
            #[clap(long, conflicts_with = "steps_file")]
            steps: Option<Text>,
            /// Read the steps JSON array from a file.
            #[clap(long)]
            steps_file: Option<Text>,
            #[clap(long)]
            json: bool,
        },
        /// Clear the retry wait of every pending step so it is claimed at the next tick.
        Run {
            id: Text,
            #[clap(long)]
            json: bool,
        },
        /// List the steps of a goal (same as `prx xin steps list`).
        Steps {
            id: Text,
            #[clap(long)]
            json: bool,
        },
        /// List every attempt of every step of a goal.
        Runs {
            id: Text,
            #[clap(long)]
            json: bool,
        },
        Pause {
            id: Text,
        },
        Resume {
            id: Text,
        },
        Cancel {
            id: Text,
        },
        Remove {
            id: Text,
        },
    }

    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    #[expect(
        clippy::large_enum_variant,
        reason = "clap subcommand: `Add` carries the flattened CLI arguments and the enum is parsed once per run"
    )]
    pub enum XinStepCommands {
        /// List the steps of a goal: position, key, status, dependencies, attempts.
        List {
            goal_id: Text,
            /// Print JSON instead of a table.
            #[clap(long)]
            json: bool,
        },
        /// Show one step.
        Get {
            id: Text,
            #[clap(long)]
            json: bool,
        },
        /// Add a step. Without `--depends-on` or `--no-depends` it depends on the
        /// goal's previous step.
        Add {
            goal_id: Text,
            name: Text,
            payload: Text,
            #[clap(long)]
            description: Option<Text>,
            #[clap(long, default_value = "agent_session", value_parser = ["agent_session", "shell"])]
            execution_mode: Text,
            #[clap(long, default_value_t = 0)]
            lease_ttl_secs: u64,
            /// Key unique within the goal (`^[a-z0-9][a-z0-9_-]{0,63}$`); `s{position}` when omitted.
            #[clap(long)]
            key: Option<Text>,
            /// Keys of the steps this one waits for; comma separated or repeated.
            #[clap(long, value_delimiter = ',', conflicts_with = "no_depends")]
            depends_on: Vec<Text>,
            /// Depend on nothing: the step runs in parallel with the others.
            #[clap(long)]
            no_depends: bool,
            /// Failed attempts after which the failure is final; unlimited when omitted.
            #[clap(long, value_parser = clap::value_parser!(u32).range(1..))]
            max_attempts: Option<u32>,
            /// First retry wait in seconds.
            #[clap(long)]
            retry_backoff_secs: Option<u64>,
            #[clap(long)]
            provider: Option<Text>,
            #[clap(long)]
            model: Option<Text>,
            #[clap(long)]
            json: bool,
        },
        /// Reset a step and its completed or running dependents to pending.
        Retry {
            id: Text,
            #[clap(long)]
            json: bool,
        },
        /// Mark a step satisfied for its dependents.
        Skip {
            id: Text,
            #[clap(long)]
            json: bool,
        },
        /// Remove a step; its dependents join its own dependencies.
        Remove {
            id: Text,
            #[clap(long)]
            json: bool,
        },
        /// List the attempts of one step.
        Runs {
            id: Text,
            #[clap(long)]
            json: bool,
        },
    }

    /// Built-in integration catalog queries.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum IntegrationCommands {
        /// Enumerate supported integrations and their status.
        List, // list catalog
        /// Inspect setup guidance and capabilities for one integration entry.
        Info {
            /// Catalog integration identifier.
            name: Text,
        },
    }

    /// Evolution dashboard and operation subcommands.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum EvolutionCommands {
        /// Show evolution runtime status dashboard
        Status,
        /// Show evolution history from JSONL logs
        History {
            /// Maximum rows to display
            #[clap(long, default_value_t = 20)]
            limit: usize,
        },
        /// Show daily digest by date (YYYY-MM-DD)
        Digest {
            /// Date in YYYY-MM-DD format (default: today UTC)
            #[clap(long)]
            date: Option<Text>,
        },
        /// Show parsed evolution_config.toml
        Config,
        /// Manually trigger one evolution cycle
        Trigger {
            /// Layer choice: L2 (managed prompt proposal, default); L1 and L3 were removed
            #[clap(long, value_enum)]
            layer: Option<EvolutionLayerArg>,
        },
        /// Compute (or apply with `--apply`) L1 DecisionEngineConfig LCB threshold & router online calibration
        Calibrate {
            /// Commit calibrated thresholds through ConfigTransactions under SideEffectGate
            #[clap(long)]
            apply: bool,
        },
        /// Stage an S8 controlled source-code PR proposal without mutating the live repository
        ProposeCode {
            /// Concise proposal title
            #[clap(long)]
            title: Text,
            /// Engineering hypothesis explaining why this source change improves reliability or fixes a failure
            #[clap(long)]
            hypothesis: Text,
            /// Repository-relative target file path (repeatable)
            #[clap(long = "target", required = true)]
            targets: Vec<Text>,
            /// Evidence reference or failure note supporting the proposal (repeatable)
            #[clap(long = "evidence")]
            evidence: Vec<Text>,
            /// Repository root directory containing the target files (defaults to `.`)
            #[clap(long)]
            repo_root: Option<Text>,
            /// Optional path to a unified diff file (when omitted, drafts patch via configured EvolutionModel)
            #[clap(long)]
            patch_file: Option<Text>,
        },
        /// List staged S8 controlled source-code PR proposals
        Proposals {
            /// Maximum proposals to display
            #[clap(long, default_value_t = 20)]
            limit: usize,
        },
        /// Inspect one staged S8 controlled source-code PR proposal and its unified diff
        ShowProposal {
            /// S8 proposal id (`s8-...`)
            proposal_id: Text,
        },
        /// Manage the unified operational lesson layer (`self/evolve/lessons.json`)
        Lessons {
            #[clap(subcommand)]
            command: EvolutionLessonCommands,
        },
        /// Manage the negative-result ledger (`self/evolve/negative_results.jsonl`)
        Negatives {
            #[clap(subcommand)]
            command: EvolutionNegativeCommands,
        },
        /// Evaluate a recorded transcript offline without re-executing external side-effect tools
        Replay {
            /// Path to the recorded baseline transcript JSON fixture
            #[clap(long)]
            transcript: Text,
            /// Optional path to a deterministic candidate transcript JSON fixture
            #[clap(long)]
            candidate_transcript: Option<Text>,
            /// Optional candidate label for the persisted replay report
            #[clap(long)]
            candidate_label: Option<Text>,
            /// Optional file containing extra candidate system instructions (for `--use-model`)
            #[clap(long)]
            candidate_prompt_file: Option<Text>,
            /// Run candidate turns through the configured EvolutionModel against recorded tool stubs
            #[clap(long)]
            use_model: bool,
            /// Record regressions or tool divergences into the negative-result ledger automatically
            #[clap(long)]
            record_negative: bool,
        },
        /// List persisted offline transcript replay evaluation reports
        Replays {
            /// Maximum replay reports to display
            #[clap(long, default_value_t = 20)]
            limit: usize,
        },
        /// Run a closed-loop S8 multi-round isolated-worktree sandbox verification loop
        #[clap(name = "s8-loop")]
        S8Loop {
            /// Repository root directory (live repository is never modified)
            #[clap(long)]
            repo: Text,
            /// Concise title for the change and staged S8 proposal
            #[clap(long)]
            title: Text,
            /// Engineering goal describing what the change must achieve
            #[clap(long)]
            goal: Text,
            /// Verification shell command executed inside the isolated worktree each round
            #[clap(long)]
            verify_cmd: Text,
            /// Maximum refinement rounds (clamped to 1..=5; defaults to 3)
            #[clap(long, default_value_t = 3)]
            max_rounds: usize,
            /// Path to a candidate unified diff file (repeatable; tried in round order)
            #[clap(long = "diff-file")]
            diff_files: Vec<Text>,
            /// Synthesize/refine diffs via the configured EvolutionModel when diffs are omitted or fail
            #[clap(long)]
            use_model: bool,
        },
        /// Distill a turn failure or correction into Unified Operational Lessons and Negative-Result Ledger
        Distill {
            /// Summary of the task or turn context
            #[clap(long)]
            task: Text,
            /// Optional failure trace to record in the negative-result ledger
            #[clap(long)]
            failure: Option<Text>,
            /// Optional resolution guidance to distill into an operational lesson
            #[clap(long)]
            resolution: Option<Text>,
            /// Scope / domain tag (defaults to `global`)
            #[clap(long, default_value = "global")]
            domain: Text,
            /// Additional tags (repeatable)
            #[clap(long = "tag")]
            tags: Vec<Text>,
        },
        /// Run a quantitative holdout benchmark suite and enforce a non-regression gate
        #[clap(name = "benchmark-gate")]
        BenchmarkGate {
            /// Path to the benchmark suite manifest JSON file
            #[clap(long)]
            suite: Text,
            /// Optional path to a baseline benchmark report JSON (or boolean array) to compare against
            #[clap(long)]
            baseline_report: Option<Text>,
        },
        /// Run one hands-free evolution autopilot tick (recurring-failure scan, holdout benchmark gate, optional S8 sandbox proposal)
        #[clap(name = "autopilot-tick")]
        AutopilotTick {
            /// Optional repository root for isolated S8 sandbox loop when `--use-model` is set
            #[clap(long)]
            repo: Option<Text>,
            /// Optional path to a holdout benchmark suite manifest JSON (defaults to `self/evolution/benchmarks/default_suite.json` if present)
            #[clap(long)]
            suite: Option<Text>,
            /// Optional path to a baseline benchmark report JSON (or boolean array)
            #[clap(long)]
            baseline_report: Option<Text>,
            /// Maximum S8 sandbox refinement rounds when triggered (clamped to 1..=3; defaults to 3)
            #[clap(long, default_value_t = 3)]
            max_rounds: usize,
            /// Allow invoking the configured EvolutionModel to draft/refine S8 sandbox proposals on regression or recurring failures
            #[clap(long)]
            use_model: bool,
            /// Opt-in: automatically roll back a non-G0 active strategy generation if the benchmark gate fails
            #[clap(long)]
            auto_rollback_strategy: bool,
        },
        /// Inspect active strategy generation, lineage, and latest process load receipt
        #[clap(name = "strategy-status")]
        StrategyStatus,
        /// Activate an approved, non-expired strategy generation (e.g. `G1`)
        #[clap(name = "strategy-activate")]
        StrategyActivate {
            /// Strategy generation version id to activate (e.g. `G1`)
            #[clap(long)]
            version_id: Text,
        },
        /// Roll back the active strategy generation to its predecessor (or disable when no prior version exists)
        #[clap(name = "strategy-rollback")]
        StrategyRollback {
            /// Human-readable reason recorded in the rollback audit trail
            #[clap(long, default_value = "manual_cli_rollback")]
            reason: Text,
            /// Optional run identifier associated with this rollback receipt
            #[clap(long)]
            run_id: Option<Text>,
        },
    }

    /// Subcommands for `prx evolution lessons`.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum EvolutionLessonCommands {
        /// List lessons sorted by empirical effectiveness
        List {
            /// Optional scope tag filter (e.g. `rust`, `mcp`, `global`)
            #[clap(long)]
            scope: Option<Text>,
            /// Include inactive or expired lessons
            #[clap(long)]
            all: bool,
            /// Maximum lessons to display
            #[clap(long, default_value_t = 20)]
            limit: usize,
        },
        /// Record or reinforce an operational lesson
        Add {
            /// Scope tag (e.g. `global`, `rust`, `mcp`, `shell`)
            #[clap(long, default_value = "global")]
            scope: Text,
            /// Condition describing when this lesson applies
            #[clap(long)]
            trigger: Text,
            /// Concrete actionable rule to inject
            #[clap(long)]
            guidance: Text,
            /// Origin category for the lesson
            #[clap(long, value_enum, default_value_t = LessonSourceArg::Manual)]
            source: LessonSourceArg,
            /// Optional supporting episode or proposal identifier
            #[clap(long)]
            evidence: Option<Text>,
            /// Retention TTL in days (defaults to 90)
            #[clap(long)]
            ttl_days: Option<i64>,
        },
        /// Record whether applying a lesson led to a successful or failed outcome
        Feedback {
            /// Lesson id (`les-...`)
            lesson_id: Text,
            /// Mark outcome as failed (omit for success)
            #[clap(long)]
            failed: bool,
        },
        /// Preview the exact prompt context block rendered from active lessons
        Context {
            /// Optional query scope tags (repeatable)
            #[clap(long = "tag")]
            tags: Vec<Text>,
            /// Maximum lessons to include
            #[clap(long, default_value_t = 8)]
            limit: usize,
        },
    }

    /// CLI source enum for `prx evolution lessons add --source`.
    #[derive(Copy, Clone, Debug, Default, Eq, PartialEq, clap::ValueEnum, Serialize, Deserialize)]
    pub enum LessonSourceArg {
        #[value(name = "episode")]
        Episode,
        #[value(name = "correction")]
        Correction,
        #[value(name = "retry")]
        Retry,
        #[value(name = "skill")]
        Skill,
        #[default]
        #[value(name = "manual")]
        Manual,
    }

    /// Subcommands for `prx evolution negatives`.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum EvolutionNegativeCommands {
        /// List recorded negative results
        List {
            /// Optional domain filter
            #[clap(long, value_enum)]
            domain: Option<NegativeDomainArg>,
            /// Optional substring filter over subject, hypothesis, or failure reason
            #[clap(long)]
            subject: Option<Text>,
            /// Maximum entries to display
            #[clap(long, default_value_t = 20)]
            limit: usize,
        },
        /// Record a rejected or failed evolution hypothesis
        Add {
            /// Evolution domain where the failure occurred
            #[clap(long, value_enum)]
            domain: NegativeDomainArg,
            /// Subject path, skill id, or task family
            #[clap(long)]
            subject: Text,
            /// Hypothesis that was attempted
            #[clap(long)]
            hypothesis: Text,
            /// Failure outcome classification
            #[clap(long, value_enum, default_value_t = NegativeOutcomeKindArg::Rejected)]
            kind: NegativeOutcomeKindArg,
            /// Concise root-cause failure reason
            #[clap(long)]
            reason: Text,
        },
    }

    /// CLI domain enum for `prx evolution negatives`.
    #[derive(Copy, Clone, Debug, Eq, PartialEq, clap::ValueEnum, Serialize, Deserialize)]
    pub enum NegativeDomainArg {
        #[value(name = "l1")]
        L1,
        #[value(name = "l2")]
        L2,
        #[value(name = "l3")]
        L3,
        #[value(name = "s8")]
        S8,
        #[value(name = "replay")]
        Replay,
    }

    /// CLI outcome kind enum for `prx evolution negatives add --kind`.
    #[derive(Copy, Clone, Debug, Default, Eq, PartialEq, clap::ValueEnum, Serialize, Deserialize)]
    pub enum NegativeOutcomeKindArg {
        #[default]
        #[value(name = "rejected")]
        Rejected,
        #[value(name = "rolled-back")]
        RolledBack,
        #[value(name = "qa-failed")]
        QaFailed,
        #[value(name = "dry-run-failed")]
        DryRunFailed,
        #[value(name = "diverged")]
        Diverged,
    }

    /// Bundle shape synthesized by `prx skills lifecycle synthesize-executable --kind`.
    #[derive(Copy, Clone, Debug, Default, Eq, PartialEq, clap::ValueEnum, Serialize, Deserialize)]
    pub enum L3BundleKindArg {
        /// Single POSIX executable script bundle
        #[default]
        #[value(name = "script")]
        Script,
        /// Multi-file bundle with shared library, primary/verifier scripts, and JSON schema
        #[value(name = "multi-file")]
        MultiFile,
        /// Local stdio JSON-RPC 2.0 MCP server bundle
        #[value(name = "mcp")]
        Mcp,
    }

    /// Fitness snapshot and migration subcommands.
    #[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize, Subcommand)]
    pub enum FitnessCommands {
        /// Show the active schedule, store path, and latest report.
        Status,
        /// Score the most recently closed calendar day.
        Run,
        /// Show v2 daily reports, newest first.
        History {
            /// Maximum reports to display.
            #[clap(long, default_value_t = 20)]
            limit: usize,
        },
        /// Export and remove legacy memory-backed fitness rows.
        MigrateLegacy {
            /// Apply the migration. Without this flag the command is read-only.
            #[clap(long)]
            apply: bool,
        },
    }

    /// Evolution layer selected by the CLI.
    #[derive(Copy, Clone, Debug, Eq, PartialEq, clap::ValueEnum, Serialize, Deserialize)]
    pub enum EvolutionLayerArg {
        /// Removed memory layer; retained to return an explicit migration error.
        #[value(name = "L1")]
        L1,
        /// Managed prompt proposals through the skills lifecycle.
        #[value(name = "L2")]
        L2,
        /// Removed strategy layer; retained to return an explicit migration error.
        #[value(name = "L3")]
        L3,
    }
}

pub use cli_subcommands::{
    ChannelCommands, CronCommands, EvolutionCommands, EvolutionLayerArg, EvolutionLessonCommands,
    EvolutionNegativeCommands, FitnessCommands, ForceCloseArg, IntegrationCommands, L3BundleKindArg, LessonSourceArg,
    MigrateCommands, NegativeDomainArg, NegativeOutcomeKindArg, PermissionsCommands, ProjectCommands, ServiceCommands,
    SkillCommands, SkillExperimentCommands, SkillExperimentProductCommands, SkillExperimentStudyCommands,
    SkillLifecycleCommands, XinCommands, XinGoalCommands, XinStepCommands,
};

#[cfg(test)]
mod module_ownership_tests {
    /// `prx chat` sends tracing to `chat.log` before the configuration is even
    /// loaded, so the inherited-embedding-default warning that `dispatch` logs
    /// is invisible to exactly the users who pay for it every turn. The binary
    /// has to write it to the real stderr instead, before dispatch hands the
    /// screen to the TUI.
    #[test]
    fn the_binary_prints_the_embedding_upgrade_notice_for_chat() {
        let main = include_str!("main/dispatch.rs");
        let call = "chat::print_embedding_upgrade_notice_to_stderr(&config);";
        let notice_at = main
            .find(call)
            .expect("main.rs must print the inherited embedding default for chat");
        let dispatch_at = main
            .find("mode::dispatch(cli.command, config).await")
            .expect("main.rs must dispatch");
        assert!(
            notice_at < dispatch_at,
            "the notice must be printed before dispatch redirects nothing and the TUI takes the screen"
        );
    }

    #[test]
    fn binary_imports_the_library_module_graph() {
        let main = include_str!("main.rs");
        for duplicate in [
            "mod acl;",
            "mod agent;",
            "mod approval;",
            "mod auth;",
            "mod decision_engine_cli;",
            "mod channels;",
            "mod chat;",
            "mod cli_tracing;",
            "mod config;",
            "mod cost;",
            "mod cron;",
            "mod daemon;",
            "mod doctor;",
            "mod evolution_cli;",
            "mod fitness_cli;",
            "mod gateway;",
            "mod health;",
            "mod heartbeat;",
            "mod hooks;",
            "mod identity;",
            "mod integrations;",
            "mod llm;",
            "mod media;",
            "mod memory;",
            "mod migration;",
            "mod multimodal;",
            "mod nodes;",
            "mod observability;",
            "mod initialization;",
            "mod plugins;",
            "mod providers;",
            "mod recovery;",
            "mod router;",
            "mod runtime;",
            "mod schema_migration;",
            "mod security;",
            "mod self_system;",
            "mod service;",
            "mod session_worker;",
            "mod skills;",
            "mod tools;",
            "mod tunnel;",
            "mod util;",
            "mod webhook;",
            "mod xin;",
        ] {
            assert!(
                !main.lines().any(|line| line.trim() == duplicate),
                "binary must import library-owned module instead of declaring `{duplicate}`"
            );
        }

        for duplicate in [
            "enum ServiceCommands",
            "enum ChannelCommands",
            "enum SkillCommands",
            "enum MigrateCommands",
            "enum CronCommands",
            "enum XinCommands",
            "enum XinGoalCommands",
            "enum XinStepCommands",
            "enum EvolutionCommands",
            "enum FitnessCommands",
            "enum EvolutionLayerArg",
            "enum IntegrationCommands",
        ] {
            assert!(
                !main.contains(duplicate),
                "binary must import library-owned command DTO `{duplicate}`"
            );
        }

        assert!(
            !main.contains("static CHAT_TRACING_RELOAD"),
            "process-global chat tracing registry must be library-owned"
        );
    }
}

#[cfg(test)]
mod secret_url_test_support;
