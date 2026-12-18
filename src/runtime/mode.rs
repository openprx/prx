//! CLI command dispatch.
//!
//! D3 (FIX-P1-21a): this module hosts the main dispatch `match` that maps a
//! fully-parsed [`Commands`] variant onto the corresponding subsystem entry
//! point. It is a **verbatim physical move** of the dispatch `match` that used
//! to live in `main.rs` immediately after the primary config load
//! (`Config::load_or_init_with_config_dir`); no behaviour, ordering, argument,
//! or control-flow change is introduced.
//!
//! Crate-layout note: although the source file lives under `src/runtime/`, this
//! CLI-only dispatch remains declared from `main.rs` via
//! `#[path = "runtime/mode.rs"] mod mode;`. Its `Commands` enum and local
//! `handle_*_command` helpers belong to binary bootstrap, while every runtime
//! subsystem and cross-boundary command DTO it calls is imported from the
//! single library-owned module graph.
//!
//! Scope notes (intentional, per the D-series plan §2.4):
//! - The five early-exit commands (`SessionWorker`, `Completions`, `Init`,
//!   `Onboard`, `Go`) are still handled in `main.rs` **before** this dispatch is
//!   reached — `SessionWorker`/`Completions`/`Init` ahead of logging init,
//!   `Onboard`/`Go` ahead of config load. They never enter [`dispatch`]. The
//!   five defensive `bail!("BUG: ... handled earlier")` arms are kept here as
//!   "should never reach" assertions, preserving the `match` exhaustiveness
//!   over [`Commands`] (a missing arm is a compile error).
//! - The plan's standalone `enum RunMode` + `Commands -> RunMode` conversion and
//!   the `ModeRunner` trait are deliberately **not** introduced in D3. Adding a
//!   parallel enum + conversion layer would be a behaviour-risk with no payoff
//!   until the unified signature exists; that formalization is the natural D5
//!   (`ModeRunner` trait) landing point. D3 is purely the dispatch move plus
//!   retention of `Commands` exhaustiveness.

use anyhow::{Context, Result};
use tokio_util::sync::CancellationToken;
use tracing::info;

use crate::config::{self, Config};
use crate::manage_cli::{self, ManageCommand};
use crate::{
    ChannelCommands, Commands, ConfigCommands, ConfigShowFormat, DoctorCommands, IntegrationCommands, ModelCommands,
};
use crate::{
    channels, chat, cron, daemon, doctor, evolution_cli, fitness_cli, gateway, integrations, memory, migration,
    service, skills,
};
use crate::{
    handle_approval_command, handle_audit_command, handle_auth_command, handle_memory_command,
    handle_permissions_command, handle_tasks_command, handle_xin_command,
};

// ══════════════════════════════════════════════════════════════════════════════
// D5/D9: ModeRunner trait + per-mode runners
// ══════════════════════════════════════════════════════════════════════════════

/// Unified entry point for the four long-running / ctrl_c-interruptible modes
/// (chat / gateway / daemon / channel-start).
///
/// Each implementor owns its own constructor arguments (config / host / port /
/// …); [`run`](ModeRunner::run) only additionally receives the external **root**
/// shutdown token. Red line (D5 scope): this trait unifies *signal plumbing only*
/// — root token cancelled = "please begin graceful exit". Each mode keeps its own
/// teardown ordering/semantics; the trait carries **no** `Arc<AppContext>` (that
/// is bootstrapped inside each `run`) and introduces **no** `ModeOutcome` (all
/// `run`s return `Result<()>`).
#[async_trait::async_trait]
pub trait ModeRunner: Send {
    async fn run(self: Box<Self>, shutdown: CancellationToken) -> Result<()>;
}

/// Interactive or single-shot chat session (graceful, ctrl_c-sensitive).
pub struct ChatRunner {
    pub h2_limits: Option<String>,
    pub h2_authority_seconds: Option<u64>,
    pub config: Config,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub temperature: f64,
    pub plain: bool,
    pub session: Option<String>,
    pub continue_last: bool,
    pub list_sessions: bool,
    /// `--message`: run one turn, print only the reply and exit.
    pub message: Option<String>,
    /// `--save`: keep the one-shot turn as a resumable session.
    pub save: bool,
    /// `--detach`: the one-shot exits after its reply instead of waiting for
    /// the Xin work its turn created.
    pub detach: bool,
    /// `--transcript`: print the stored transcript of this session and exit.
    pub transcript: Option<String>,
    /// `--last-run`: only the newest run of the `--transcript` session.
    pub last_run: bool,
}

#[async_trait::async_trait]
impl ModeRunner for ChatRunner {
    async fn run(self: Box<Self>, shutdown: CancellationToken) -> Result<()> {
        let me = *self;
        if let Some(session) = me.transcript {
            return chat::print_transcript(me.config, &session, me.last_run).await;
        }
        // The fullscreen, `--plain` and `--message` sessions host the Xin
        // dispatcher; a listing, read-only external project inspection, or
        // controlled experiment session does not.
        if me.list_sessions
            || me.config.is_read_only_external_project()
            || me.h2_limits.is_some()
            || me.h2_authority_seconds.is_some()
        {
            return me.run_session(shutdown).await;
        }
        let interactive = me.message.is_none();
        let host = openprx::XinChatHost::start(&me.config, false);
        let cron_host = openprx::CronChatHost::start(&me.config);
        let result = me.run_session(shutdown).await;
        if let Some(ch) = cron_host {
            ch.stop().await;
        }
        if let Some(host) = host {
            // Every exit path of the session returns here: stop dispatching,
            // abort the runs and hand what was still running to the next process.
            let report = host.stop().await;
            let released = report.released_steps + report.released_tasks;
            if interactive && released > 0 {
                eprintln!("Xin: {released} running steps released for the next process");
            }
        }
        result
    }
}

impl ChatRunner {
    async fn run_session(self, shutdown: CancellationToken) -> Result<()> {
        let me = self;
        if let Some(message) = me.message {
            return chat::run_message(
                me.config,
                me.provider,
                me.model,
                me.temperature,
                chat::ChatMessageRequest {
                    message,
                    save: me.save,
                    session: me.session.or_else(|| me.continue_last.then(|| "last".to_string())),
                    detach: me.detach,
                },
                shutdown,
            )
            .await;
        }
        match (me.h2_limits, me.h2_authority_seconds) {
            (Some(limits), Some(seconds)) => {
                anyhow::ensure!(
                    !me.plain && !me.list_sessions && me.provider.is_none() && me.model.is_none(),
                    "controlled H2 chat requires the configured fullscreen runtime"
                );
                let temperature = me.config.default_temperature;
                return chat::run_controlled(
                    me.config,
                    None,
                    None,
                    temperature,
                    false,
                    me.session.or_else(|| me.continue_last.then(|| "last".to_string())),
                    shutdown,
                    limits,
                    seconds,
                )
                .await;
            }
            (None, None) => {}
            _ => anyhow::bail!("controlled H2 chat requires both explicit ceilings and authority lifetime"),
        }
        let mut session = me.session.or_else(|| me.continue_last.then(|| "last".to_string()));
        loop {
            let result = chat::run(
                me.config.clone(),
                me.provider.clone(),
                me.model.clone(),
                me.temperature,
                me.plain,
                session.clone(),
                me.list_sessions,
                shutdown.child_token(),
            )
            .await;
            match result {
                Err(error) if error.is::<chat::SessionErased>() && !shutdown.is_cancelled() => {
                    // The old chat drained before returning this marker. A new
                    // identity cannot inherit callbacks or cached erased text.
                    session = None;
                }
                result => return result,
            }
        }
    }
}

/// HTTP gateway server (graceful drain on shutdown).
pub struct GatewayRunner {
    pub h2_principal: Option<String>,
    pub h2_limits: Option<String>,
    pub h2_authority_seconds: Option<u64>,
    pub host: String,
    pub port: u16,
    pub config: Config,
}

#[async_trait::async_trait]
impl ModeRunner for GatewayRunner {
    async fn run(self: Box<Self>, shutdown: CancellationToken) -> Result<()> {
        let me = *self;
        match (me.h2_principal, me.h2_limits, me.h2_authority_seconds) {
            (Some(principal), Some(limits), Some(seconds)) => {
                return gateway::run_gateway_controlled(
                    &me.host, me.port, me.config, shutdown, principal, limits, seconds,
                )
                .await;
            }
            (None, None, None) => {}
            _ => anyhow::bail!("controlled H2 gateway requires principal, ceilings and authority lifetime"),
        }
        // Direct `prx gateway` CLI path: pass `None`, so run_gateway builds its own
        // SharedConfig and runs its own config file watcher on it.
        gateway::run_gateway(&me.host, me.port, me.config, None, shutdown).await
    }
}

/// Background daemon (gateway + supervised channels, abort-style teardown).
pub struct DaemonRunner {
    pub config: Config,
    pub host: String,
    pub port: u16,
}

#[async_trait::async_trait]
impl ModeRunner for DaemonRunner {
    async fn run(self: Box<Self>, shutdown: CancellationToken) -> Result<()> {
        let me = *self;
        daemon::run(me.config, me.host, me.port, shutdown).await
    }
}

/// `prx channel start` — supervise all configured inbound channels.
pub struct ChannelStartRunner {
    pub config: Config,
}

#[async_trait::async_trait]
impl ModeRunner for ChannelStartRunner {
    async fn run(self: Box<Self>, shutdown: CancellationToken) -> Result<()> {
        let me = *self;
        channels::start_channels(me.config, shutdown).await
    }
}

/// Whether `dispatch` should install a process-level signal task (SIGINT +
/// SIGTERM on unix, ctrl_c elsewhere) that cancels the root shutdown token for
/// this command (D5/D9 §3.3.3 explicit whitelist).
///
/// Only the three "long-running + gracefully signal-interruptible" modes opt in:
/// gateway / daemon / channel-start. Everything else — **chat** (including
/// `chat --message`) and every query/management subcommand — returns `false`:
/// chat owns ctrl_c internally (single-press cancels generation, double-press
/// exits); a dispatch-level signal task would steal the first ctrl_c and break
/// that contract.
///
/// `command` is borrowed (`&Commands`) — `matches!` here must not move it, or the
/// subsequent owning `match` in [`dispatch`] would fail to compile.
pub const fn should_bind_signal(command: &Commands) -> bool {
    matches!(
        command,
        Commands::Gateway { .. }
            | Commands::Daemon { .. }
            | Commands::Channel {
                channel_command: ChannelCommands::Start
            }
    )
}

/// Whether this mode starts a long-running agent runtime, and therefore should
/// say out loud that its vector recall came from an upgraded default rather
/// than from the operator's configuration.
pub const fn starts_agent_runtime(command: &Commands) -> bool {
    matches!(
        command,
        Commands::Chat {
            message: None,
            transcript: None,
            ..
        } | Commands::Gateway { .. }
            | Commands::Daemon { .. }
            | Commands::Channel {
                channel_command: ChannelCommands::Start
            }
    )
}

/// Spawn the process-level shutdown signal task for whitelisted modes. On unix
/// this listens for both SIGINT (ctrl_c) and SIGTERM; elsewhere ctrl_c only.
/// First signal cancels the root token, asking the active mode to drain.
fn spawn_signal_task(root: CancellationToken) {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate());
            match sigterm {
                Ok(mut sigterm) => {
                    tokio::select! {
                        res = tokio::signal::ctrl_c() => {
                            if let Err(e) = res {
                                tracing::warn!("failed to listen for ctrl_c: {e}");
                                return;
                            }
                        }
                        _ = sigterm.recv() => {}
                    }
                }
                Err(e) => {
                    tracing::warn!("failed to register SIGTERM handler, ctrl_c only: {e}");
                    if let Err(e) = tokio::signal::ctrl_c().await {
                        tracing::warn!("failed to listen for ctrl_c: {e}");
                        return;
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            if let Err(e) = tokio::signal::ctrl_c().await {
                tracing::warn!("failed to listen for ctrl_c: {e}");
                return;
            }
        }
        tracing::info!("shutdown signal received; requesting graceful shutdown");
        crate::runtime::shutdown::mark_stopping();
        root.cancel();
    });
}

/// Dispatch a fully-parsed CLI command after the primary config load.
///
/// This is the verbatim move of the former `main.rs` `match cli.command { ... }`
/// block; `command` is the value previously matched as `cli.command` and
/// `config` is the value previously bound from `Config::load_or_init_with_config_dir`.
#[allow(clippy::too_many_lines)]
pub async fn dispatch(command: Commands, config: Config) -> Result<()> {
    openprx::agent::prompt::set_share_host_identity(config.agent.prompt.share_host_identity);
    // D5/D9 §3.3.3: single root shutdown token for this dispatch. The signal
    // source is installed via an *explicit whitelist* (see `should_bind_signal`)
    // — only gateway / daemon / channel-start get a dispatch-owned
    // SIGINT+SIGTERM task. chat and query commands never do (chat owns ctrl_c
    // internally). Borrow `&command` so the owning `match`
    // below still consumes it.
    let root_shutdown = CancellationToken::new();
    // Long-running work is normal business in an unbounded runtime, so this
    // sweeper only ever *logs*: it must never terminate anything. See
    // `registry::warn_long_running` for the full rationale.
    crate::runtime::registry::start_long_task_warner(crate::runtime::registry::long_task_warn_threshold(
        config.runtime.long_task_warn_secs,
    ));
    // The opposite mechanism, and the only one that ends work by itself: a turn
    // that goes completely silent is hung, not long, and is terminated. Reset by
    // any progress, so it never bounds how long a working turn may run. See
    // `crate::agent::idle` for why these two must stay separate.
    crate::agent::idle::install(config.runtime.idle_hang_secs);
    if should_bind_signal(&command) {
        spawn_signal_task(root_shutdown.clone());
    }
    // An upgrade alone can turn on local vector recall, because the serde
    // default for `memory.embedding_provider` flipped. Say so on every start of
    // a long-running runtime until the operator writes the key either way.
    if starts_agent_runtime(&command) {
        if let Some(notice) = config.embedding_default_upgrade_notice() {
            tracing::warn!("{notice}");
        }
    }
    match command {
        Commands::Init { .. } | Commands::Token { .. } => {
            anyhow::bail!("BUG: Init command should have been handled earlier")
        }
        Commands::Completions { .. } => anyhow::bail!("BUG: Completions command should have been handled earlier"),
        Commands::SessionWorker { .. } => anyhow::bail!("BUG: SessionWorker command should have been handled earlier"),
        #[cfg(feature = "test-mock")]
        Commands::MailboxHarness { .. } => anyhow::bail!("MailboxHarness must be handled before runtime dispatch"),
        Commands::Go { .. } => anyhow::bail!("BUG: Go command should have been handled earlier"),

        Commands::Chat {
            h2_limits,
            h2_authority_seconds,
            provider,
            model,
            temperature,
            plain,
            session,
            continue_last,
            list_sessions,
            message,
            save,
            detach,
            transcript,
            last_run,
            workdir: _,
        } => {
            // D5/D9 (A6): drive via ModeRunner with the dispatch root token. chat
            // is *not* whitelisted for a dispatch signal task — its internal
            // ctrl_c single/double-press handler is the sole owner of ctrl_c and
            // cancels this same root token. Passing it here keeps the plumbing
            // uniform without introducing a competing external signal source.
            Box::new(ChatRunner {
                h2_limits,
                h2_authority_seconds,
                config,
                provider,
                model,
                temperature,
                plain,
                session,
                continue_last,
                list_sessions,
                message,
                save,
                detach,
                transcript,
                last_run,
            })
            .run(root_shutdown.clone())
            .await
        }

        Commands::Gateway {
            port,
            host,
            h2_principal,
            h2_limits,
            h2_authority_seconds,
        } => {
            let port = port.unwrap_or(config.gateway.port);
            let host = host.unwrap_or_else(|| config.gateway.host.clone());
            if port == 0 {
                info!("🚀 Starting OpenPRX Gateway on {host} (random port)");
            } else {
                info!("🚀 Starting OpenPRX Gateway on {host}:{port}");
            }
            // D5/D9 (A6): whitelisted — dispatch installs a SIGINT+SIGTERM signal
            // task that cancels the root token; run_gateway drains gracefully.
            Box::new(GatewayRunner {
                h2_principal,
                h2_limits,
                h2_authority_seconds,
                host,
                port,
                config,
            })
            .run(root_shutdown.clone())
            .await
        }

        Commands::Daemon { port, host } => {
            let port = port.unwrap_or(config.gateway.port);
            let host = host.unwrap_or_else(|| config.gateway.host.clone());
            if port == 0 {
                info!("🧠 Starting OpenPRX Daemon on {host} (random port)");
            } else {
                info!("🧠 Starting OpenPRX Daemon on {host}:{port}");
            }
            // D5/D9 (A6): whitelisted — dispatch installs a SIGINT+SIGTERM signal
            // task that cancels the root token; daemon aborts its supervised tasks.
            Box::new(DaemonRunner { config, host, port })
                .run(root_shutdown.clone())
                .await
        }

        // Runtime work inspection and manual kill. Read-only for the local
        // process: it is an HTTP client of whichever process owns the work.
        Commands::Tasks { tasks_command } => handle_tasks_command(tasks_command, &config).await,

        #[cfg(feature = "wasm-plugins")]
        Commands::Plugin { command } => openprx::plugins::cli::handle(&config, command).await,
        Commands::Cost { json } => {
            let report = openprx::cost::tracker::workspace_cost_report(&config.workspace_dir)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("Workspace costs (UTC; advisory snapshot {})", report.as_of_utc);
                for (label, totals) in [
                    ("Today", &report.today),
                    ("Month", &report.month),
                    ("All time", &report.all_time),
                ] {
                    let subscription = if totals.subscription_requests > 0 {
                        format!(
                            " ({} subscription-billed; no per-token cost)",
                            totals.subscription_requests
                        )
                    } else {
                        String::new()
                    };
                    println!(
                        "{label}: ${:.6}; {} tokens; {} requests ({} with reported usage){subscription}",
                        totals.cost_usd, totals.total_tokens, totals.requests, totals.reported_requests
                    );
                }
                println!(
                    "Outstanding reservations: {} micro-USD; {} reserved requests; {} dispatched requests awaiting settlement",
                    report.outstanding_reservation_micro_usd,
                    report.reserved_requests,
                    report.unsettled_dispatched_requests
                );
                println!(
                    "Reservation amounts include estimates and are not additional settled charges or vendor billing caps."
                );
            }
            Ok(())
        }

        Commands::Status { json } => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({"runtime_path":openprx::runtime::host_bootstrap::runtime_path(&config)?})
                );
                return Ok(());
            }
            println!("🦀 OpenPRX Status");
            println!();
            println!("Version:     {}", env!("CARGO_PKG_VERSION"));
            println!("Workspace:   {}", config.workspace_dir.display());
            println!("Config:      {}", config.config_path.display());
            println!();
            println!(
                "🤖 Provider:      {}",
                crate::providers::redact_endpoint_userinfo(crate::providers::selection::default_provider(&config))
            );
            println!(
                "   Model:         {}",
                config.default_model.as_deref().unwrap_or("(default)")
            );
            println!("📊 Observability:  {}", config.observability.backend);
            println!("🛡️  Autonomy:      {:?}", config.autonomy.level);
            println!("⚙️  Runtime:       {}", config.runtime.kind);
            let effective_memory_backend =
                memory::effective_memory_backend_name(&config.memory.backend, Some(&config.storage.provider.config));
            println!("💓 Heartbeat:      every {}min", config.heartbeat.interval_minutes);
            println!(
                "🧠 Memory:         {} (semantic auto-promote: {})",
                effective_memory_backend,
                if config.memory.auto_save && config.memory.semantic.auto_promote_user_messages {
                    "on"
                } else {
                    "off"
                }
            );

            println!();
            println!("Security:");
            println!("  Autonomy level:    {:?}", config.autonomy.level);
            if config.autonomy.workspace_only {
                println!("  Workspace only:    true (below full autonomy)");
            }
            if !config.autonomy.forbidden_paths.is_empty() {
                println!(
                    "  Forbidden paths:   {} (below full autonomy)",
                    config.autonomy.forbidden_paths.len()
                );
            }
            let mut limits = Vec::new();
            if let Some(cents) = config.autonomy.max_cost_per_day_cents {
                limits.push(format!("policy ${:.2}/day", f64::from(cents) / 100.0));
            }
            if let Some(usd) = config.cost.daily_limit_usd {
                limits.push(format!("cost ${usd:.2}/day"));
            }
            if let Some(usd) = config.cost.monthly_limit_usd {
                limits.push(format!("cost ${usd:.2}/month"));
            }
            if limits.is_empty() {
                println!("  Cost limits:       no limit set");
            } else {
                println!("  Cost limits:       {}", limits.join(", "));
            }
            println!("  Audit logging:     enabled");
            println!("  Audit log path:    {}", config.security.audit.log_path);
            println!();
            println!("Channels:");
            println!("  CLI:      ✅ always");
            for (name, configured) in channels::channel_configuration_statuses(&config) {
                println!(
                    "  {name:14} {}",
                    if configured {
                        "✅ configured"
                    } else {
                        "❌ not configured"
                    }
                );
            }
            println!();
            Ok(())
        }

        Commands::A2a { command } => {
            println!("{}", openprx::messaging::a2a::cli::run(command, config).await?);
            Ok(())
        }
        Commands::Permissions { permissions_command } => handle_permissions_command(permissions_command).await,
        Commands::Project { project_command } => {
            chat::project_trust::handle_project_cli_command(project_command, &config)
        }
        Commands::Memory { memory_command } => handle_memory_command(memory_command, &config).await,

        Commands::Evolution {
            json,
            evolution_command,
        } => evolution_cli::handle_command(evolution_command, json, &config).await,

        Commands::Research { command } => {
            let rendered = openprx::research::cli::handle_command(command, &config).await?;
            println!("{rendered}");
            Ok(())
        }

        Commands::Skydive { command } => {
            if let Some(rendered) = openprx::skydive::handle_skydive_command(command)? {
                println!("{rendered}");
            }
            Ok(())
        }

        Commands::Causal { .. } => {
            println!("{}", openprx::decision_engine_cli::CAUSAL_DEPRECATION);
            Ok(())
        }
        Commands::DecisionEngine { json, command } => match command {
            // Configuration changes go through the management CLI: the same
            // plan text and apply flags as `prx providers`.
            openprx::decision_engine_cli::DecisionEngineCommands::Config { command } => {
                manage_cli::run_process(ManageCommand::DecisionEngine(command), config).await
            }
            openprx::decision_engine_cli::DecisionEngineCommands::Status => {
                openprx::decision_engine_cli::run_status(&config, json, &mut std::io::stdout(), &mut std::io::stderr())
                    .await
            }
            read => {
                let mut stdout = std::io::stdout().lock();
                openprx::decision_engine_cli::run_read(&config, json, &read, &mut stdout)
            }
        },
        Commands::Fitness { json, fitness_command } => {
            fitness_cli::handle_command(fitness_command, json, &config).await
        }

        Commands::Cron { cron_command } => cron::handle_command(cron_command, &config),

        Commands::Xin { xin_command } => handle_xin_command(xin_command, &config).await,

        Commands::Models { model_command } => {
            manage_cli::run_process(
                ManageCommand::Models(model_command.unwrap_or(ModelCommands::List {
                    provider: None,
                    operation: None,
                    executable: false,
                })),
                config,
            )
            .await
        }

        Commands::Providers { providers_command } => {
            manage_cli::run_process(ManageCommand::Providers(providers_command), config).await
        }

        Commands::Routes { routes_command } => {
            manage_cli::run_process(ManageCommand::Routes(routes_command), config).await
        }

        Commands::Service {
            service_command,
            service_init,
        } => {
            let init_system = service_init.parse()?;
            service::handle_command(&service_command, &config, init_system).await
        }

        Commands::Doctor { doctor_command } => match doctor_command {
            Some(DoctorCommands::Models {
                provider,
                all_providers,
                use_cache,
            }) => {
                let config_for_models = config.clone();
                crate::runtime::blocking::spawn_blocking(move || {
                    doctor::run_models(&config_for_models, provider.as_deref(), all_providers, use_cache)
                })
                .await
                .map_err(|e| anyhow::anyhow!("doctor models task failed: {e}"))?
            }
            Some(DoctorCommands::Memory) => doctor::run_memory(&config),
            Some(DoctorCommands::Runtime) => doctor::run_runtime(&config).await,
            Some(DoctorCommands::Ingress) => {
                let config_for_ingress = config.clone();
                crate::runtime::blocking::spawn_blocking(move || doctor::run_ingress(&config_for_ingress))
                    .await
                    .map_err(|e| anyhow::anyhow!("doctor ingress task failed: {e}"))?
            }
            None => {
                // `doctor::run` is fully synchronous (filesystem probes plus
                // short-lived `df`/`--version` subprocesses); keep it off the
                // async workers the same way `doctor models` does.
                let config_for_doctor = config.clone();
                crate::runtime::blocking::spawn_blocking(move || doctor::run(&config_for_doctor))
                    .await
                    .map_err(|e| anyhow::anyhow!("doctor task failed: {e}"))?
            }
        },

        Commands::Channel { channel_command } => match channel_command {
            ChannelCommands::Start => {
                // D5/D9 (A6): whitelisted — dispatch installs a SIGINT+SIGTERM
                // signal task that cancels the root token; the channel supervisor
                // breaks out of its listener loop on cancellation.
                Box::new(ChannelStartRunner { config }).run(root_shutdown.clone()).await
            }
            ChannelCommands::Doctor => channels::doctor_channels(config).await,
            other => channels::handle_command(other, &config).await,
        },

        Commands::Integrations { integration_command } => {
            integrations::handle_command(integration_command.unwrap_or(IntegrationCommands::List), &config)
        }

        Commands::Skills { skill_command } => skills::handle_command(skill_command, &config).await,

        Commands::Migrate { migrate_command } => migration::handle_command(migrate_command, &config).await,

        Commands::Auth { auth_command } => handle_auth_command(auth_command, &config).await,

        Commands::Approval { approval_command } => handle_approval_command(approval_command, &config),

        Commands::Audit { audit_command } => handle_audit_command(audit_command, &config),

        Commands::Config { config_command } => match config_command {
            ConfigCommands::Show { format } => {
                let value = config::secret_paths::redacted_stored_toml(&config)?;
                match format {
                    ConfigShowFormat::Toml => {
                        println!(
                            "{}",
                            toml::to_string_pretty(&value).context("Failed to serialize config as TOML")?
                        );
                    }
                    ConfigShowFormat::Json => {
                        let json = serde_json::to_value(&value).context("Failed to convert config to JSON")?;
                        println!("{}", serde_json::to_string_pretty(&json)?);
                    }
                }
                Ok(())
            }
            ConfigCommands::Schema => {
                let schema = schemars::schema_for!(config::Config);
                println!("{}", serde_json::to_string_pretty(&schema)?);
                Ok(())
            }
            ConfigCommands::Split { dry_run } => {
                let preview = config::files::write_split_config(&config, dry_run).await?;
                if dry_run {
                    println!("{preview}");
                } else {
                    println!(
                        "Split configuration written to {} and {}",
                        config.config_path.display(),
                        config::files::config_dir_path(&config.config_path).display()
                    );
                }
                Ok(())
            }
            ConfigCommands::Merge => {
                config::files::merge_split_config(&config).await?;
                println!("Merged configuration into {}", config.config_path.display());
                Ok(())
            }
            management @ (ConfigCommands::Plan { .. }
            | ConfigCommands::Autonomy { .. }
            | ConfigCommands::BraveKey { .. }
            | ConfigCommands::Apply { .. }
            | ConfigCommands::History { .. }
            | ConfigCommands::Rollback { .. }
            | ConfigCommands::Status
            | ConfigCommands::Agents { .. }) => {
                manage_cli::run_process(ManageCommand::Config(management), config).await
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChannelCommands, Commands};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio_util::sync::CancellationToken;

    // ── Mock ModeRunner: verifies the trait is usable, that `run` is invoked
    //    exactly once, and that the external shutdown token propagates through. ──

    struct MockRunner {
        ran: Arc<AtomicBool>,
        observed_cancel: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl ModeRunner for MockRunner {
        async fn run(self: Box<Self>, shutdown: CancellationToken) -> Result<()> {
            self.ran.store(true, Ordering::SeqCst);
            // The runner observes the external root token: when the caller cancels
            // it, the runner sees the request and returns gracefully.
            shutdown.cancelled().await;
            self.observed_cancel.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn mock_runner_run_is_invoked_and_shutdown_propagates() {
        let ran = Arc::new(AtomicBool::new(false));
        let observed = Arc::new(AtomicBool::new(false));
        let runner = Box::new(MockRunner {
            ran: ran.clone(),
            observed_cancel: observed.clone(),
        });
        let token = CancellationToken::new();
        let token_for_run = token.clone();
        let handle = tokio::spawn(async move { runner.run(token_for_run).await });

        // Give the runner a chance to start and park on `cancelled()`.
        tokio::task::yield_now().await;
        assert!(ran.load(Ordering::SeqCst), "run() must have been invoked");
        assert!(!observed.load(Ordering::SeqCst), "must still be awaiting cancellation");

        // Cancelling the *external* root token must unblock the runner.
        token.cancel();
        let result = handle.await.expect("test: runner task must join");
        assert!(result.is_ok(), "graceful run returns Ok");
        assert!(
            observed.load(Ordering::SeqCst),
            "runner must observe external shutdown cancellation"
        );
    }

    #[tokio::test]
    async fn mock_runner_returns_without_shutdown() {
        // A runner that finishes on its own (never observing cancellation) still
        // returns Ok — the token is a request, not a mandatory await point.
        struct ImmediateRunner;
        #[async_trait::async_trait]
        impl ModeRunner for ImmediateRunner {
            async fn run(self: Box<Self>, _shutdown: CancellationToken) -> Result<()> {
                Ok(())
            }
        }
        let token = CancellationToken::new();
        assert!(Box::new(ImmediateRunner).run(token).await.is_ok());
    }

    // ── Signal whitelist regression (§3.3.4 quick reference). The three long-running,
    //    gracefully-interruptible modes opt in; chat / all query+management
    //    commands must NOT bind a dispatch signal task. ──

    #[test]
    fn whitelist_binds_gateway_daemon_channel_start() {
        assert!(should_bind_signal(&Commands::Gateway {
            port: None,
            host: None,
            h2_principal: None,
            h2_limits: None,
            h2_authority_seconds: None
        }));
        assert!(should_bind_signal(&Commands::Daemon { port: None, host: None }));
        assert!(should_bind_signal(&Commands::Channel {
            channel_command: ChannelCommands::Start
        }));
    }

    fn chat_command() -> Commands {
        Commands::Chat {
            h2_limits: None,
            h2_authority_seconds: None,
            provider: None,
            model: None,
            temperature: 0.7,
            plain: false,
            session: None,
            continue_last: false,
            list_sessions: false,
            message: None,
            save: false,
            detach: false,
            transcript: None,
            last_run: false,
            workdir: None,
        }
    }

    #[test]
    fn whitelist_excludes_chat() {
        // chat owns ctrl_c internally (single-press cancel / double-press exit);
        // a dispatch signal task would steal the first ctrl_c and break that.
        assert!(!should_bind_signal(&Commands::Chat {
            h2_limits: None,
            h2_authority_seconds: None,
            provider: None,
            model: None,
            temperature: 0.7,
            plain: false,
            session: None,
            continue_last: false,
            list_sessions: false,
            message: None,
            save: false,
            detach: false,
            transcript: None,
            last_run: false,
            workdir: None,
        }));
    }

    #[test]
    fn whitelist_excludes_non_start_channel_subcommands() {
        // Only `channel start` is long-running; doctor/list/etc. are query-style.
        assert!(!should_bind_signal(&Commands::Channel {
            channel_command: ChannelCommands::Doctor
        }));
        assert!(!should_bind_signal(&Commands::Channel {
            channel_command: ChannelCommands::List
        }));
    }

    // ── starts_agent_runtime ─────────────────────────────────────
    //
    // This list decides whether an operator is told that local vector recall is
    // on because the shipped default moved. Dropping an entry costs a silent
    // per-turn embedding on that entry point, so every branch is pinned.

    #[test]
    fn long_running_runtimes_announce_the_inherited_embedding_default() {
        assert!(starts_agent_runtime(&chat_command()));
        assert!(starts_agent_runtime(&Commands::Gateway {
            port: None,
            host: None,
            h2_principal: None,
            h2_limits: None,
            h2_authority_seconds: None
        }));
        assert!(starts_agent_runtime(&Commands::Daemon { port: None, host: None }));
        assert!(starts_agent_runtime(&Commands::Channel {
            channel_command: ChannelCommands::Start
        }));
    }

    #[test]
    fn short_lived_and_query_commands_do_not_announce_it() {
        let mut one_shot = chat_command();
        // `chat --message` runs one turn and exits; the notice belongs on the
        // entry points that keep paying for the default every turn.
        let Commands::Chat { message, .. } = &mut one_shot else {
            panic!("test: chat_command builds Commands::Chat");
        };
        *message = Some("hi".into());
        assert!(!starts_agent_runtime(&one_shot));
        // Only `channel start` is a runtime; the rest are queries.
        assert!(!starts_agent_runtime(&Commands::Channel {
            channel_command: ChannelCommands::Doctor
        }));
        assert!(!starts_agent_runtime(&Commands::Channel {
            channel_command: ChannelCommands::List
        }));
        assert!(!starts_agent_runtime(&Commands::Status { json: false }));
        assert!(!starts_agent_runtime(&Commands::Providers {
            providers_command: None
        }));
        assert!(!starts_agent_runtime(&Commands::Doctor { doctor_command: None }));
    }

    /// The two whitelists are deliberately different: chat owns its own ctrl_c
    /// and must never get a dispatch-owned signal task, but it is exactly the
    /// entry point that has to carry the notice.
    #[test]
    fn chat_is_the_one_command_the_two_whitelists_disagree_on() {
        let chat = chat_command();
        assert!(starts_agent_runtime(&chat));
        assert!(!should_bind_signal(&chat));
    }

    #[test]
    fn whitelist_excludes_query_and_management_commands() {
        // A representative sample of query / management commands — none long-running.
        assert!(!should_bind_signal(&Commands::Status { json: false }));
        assert!(!should_bind_signal(&Commands::Providers {
            providers_command: None
        }));
        assert!(!should_bind_signal(&Commands::Doctor { doctor_command: None }));
    }
}
