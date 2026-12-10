mod capability;
mod context;
mod operator_source;
mod ordinary_source;
mod paths;
mod prompt;
mod provider;
mod run;
mod steering;
#[cfg(test)]
pub(crate) mod tests;
mod tools;
mod validate;

pub(crate) use self::capability::AuthenticatedWorkerTransport;
#[cfg(unix)]
use self::capability::capability_expiry_from_env;
use self::paths::parse_tools_override;
use self::run::run_authenticated_manifest;
pub(crate) use self::run::worker_child_skill_reader;
use self::steering::spawn_stdin_control_reader;
use self::validate::{validate_worker_cli_overrides, validate_worker_manifest_with_capability_env};
use crate::config::Config;
use crate::session_worker::protocol::{WorkerManifest, WorkerResult};
use crate::session_worker::refusal::{self, WorkerRefusalReason};
use crate::tools::sessions_spawn::STEER_CHANNEL_CAPACITY;
use anyhow::{Context, Result};
use std::sync::Arc;

fn write_worker_result(result: &impl serde::Serialize) -> Result<()> {
    super::stdout::terminal(result)
}

/// Validate the sealed manifest, scrub the capability material, and only then
/// start the run.
///
/// `read_stdin_control_frames` asks for the post-manifest stdin reader. It is
/// started **after** `scrub_capability_env`, never before: that scrub uses
/// `unsafe { remove_var }`, whose soundness argument is that nothing else in
/// this process can be reading the environment while it runs (see the SAFETY
/// note on `scrub_capability_env` for what actually holds — the worker is
/// emphatically *not* single-threaded here). The reader is the first thread
/// this path starts, so starting it earlier would break exactly that argument,
/// and the steering protocol stays strictly downstream of authentication.
async fn run_manifest(
    manifest: WorkerManifest,
    read_stdin_control_frames: bool,
    explicit_config_dir: Option<&str>,
) -> Result<WorkerResult> {
    let env_capability = std::env::var("OPENPRX_SESSION_WORKER_CAPABILITY").ok();
    // Validate up front, then scrub the capability material from the environment
    // so it cannot leak to any grandchild process or be re-read after boot.
    let validation = validate_worker_manifest_with_capability_env(&manifest, env_capability.as_deref());
    scrub_capability_env();
    let transport = validation.map_err(refusal::tag(WorkerRefusalReason::ManifestInvalid))?;
    #[cfg(feature = "test-mock")]
    super::mailbox_harness::install_worker_model(&manifest)?;
    let (mailbox_tx, mailbox_rx) = if read_stdin_control_frames {
        if let Some(address) = manifest.session_addr.as_ref() {
            anyhow::ensure!(
                manifest.owner_id.as_deref() == Some(address.owner.as_str())
                    && manifest.agent_id.as_deref().unwrap_or("main") == address.agent,
                "worker mailbox identity differs from sealed manifest"
            );
            let (tx, rx) = super::mailbox::worker_mailbox(address.clone(), manifest.run_id.clone())?;
            (Some(tx), Some(rx))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };
    let frame_auth = manifest
        .session_addr
        .as_ref()
        .map(|_| super::frame_auth::FrameAuth::worker(transport.key.clone(), &manifest.run_id));
    if let Some(auth) = &frame_auth {
        super::stdout::authenticate(auth.clone())?;
    }
    if read_stdin_control_frames {
        // Stdout is the parent's frame pipe from here on (signed when the
        // frame authentication above is installed); every managed shell
        // command reports its process group so the parent's kill reaches it.
        super::stdout::enable_process_group_reports();
    }
    let steer_rx = read_stdin_control_frames.then(|| {
        let (steer_tx, steer_rx) = tokio::sync::mpsc::channel::<String>(STEER_CHANNEL_CAPACITY);
        spawn_stdin_control_reader(steer_tx, mailbox_tx, frame_auth);
        steer_rx
    });
    run_authenticated_manifest(manifest, steer_rx, mailbox_rx, explicit_config_dir, Some(transport)).await
}

/// Remove the capability-bearing environment variables after validation.
fn scrub_capability_env() {
    // SAFETY: `remove_var` is unsafe on edition 2024 because mutating the
    // process environment races with a concurrent `getenv` on another thread.
    // The obligation is therefore "no other thread touches the environment for
    // the duration of this call", which is *not* the same as the process being
    // single-threaded — and single-threaded is what this comment used to claim
    // and is plainly false: `main` builds a multi-threaded tokio runtime before
    // `async_main` runs, so scheduler threads already exist by the time any of
    // this executes.
    //
    // What actually holds is an ordering property of the session-worker entry
    // path, and all of it is on one task:
    //
    // * `async_main` dispatches to `Commands::SessionWorker` (`src/main.rs`)
    //   having done nothing but install the rustls provider and parse the CLI:
    //   no `tokio::spawn`, no `spawn_blocking`. The runtime's worker threads
    //   therefore hold no work at all and sit in the scheduler park loop, which
    //   reads no environment. `run_from_stdin` then installs the worker's
    //   tracing subscriber inline on this same task: it starts no thread and
    //   its one environment read (`RUST_LOG`) happens here, before the scrub.
    // * `run_from_stdin` reads and validates the manifest inline on this task.
    //   The one environment read on that stretch — the capability and its
    //   expiry — happens on this same thread, before this call.
    // * Every thread and process this worker later creates is created after
    //   this point: `spawn_stdin_control_reader` (deliberately sequenced after
    //   the scrub), everything `run_validated_manifest` builds, and any
    //   grandchild that would otherwise inherit the capability.
    //
    // So the safety is positional, not structural: it rests on nothing being
    // spawned earlier on this path, and no compiler check enforces that. Work
    // added to `async_main` ahead of the `SessionWorker` branch — a subscriber,
    // a background task, an eager pool — would reintroduce the race silently,
    // which is the reason the ordering is written down here rather than assumed.
    #[allow(unsafe_code)]
    unsafe {
        std::env::remove_var("OPENPRX_SESSION_WORKER_CAPABILITY");
        std::env::remove_var("OPENPRX_SESSION_WORKER_CAPABILITY_EXPIRY");
    }
}

/// Accept legacy inline JSON and authenticated local reference envelopes.
fn parse_worker_manifest_line(raw: &str) -> Result<WorkerManifest> {
    let value: serde_json::Value = serde_json::from_str(raw)?;
    if value.get("worker_manifest_reference").is_some() {
        anyhow::ensure!(raw.len() < 3072, "worker reference exceeds stdin byte bound");
        #[cfg(unix)]
        {
            let capability = std::env::var("OPENPRX_SESSION_WORKER_CAPABILITY")
                .context("worker reference capability env missing")?;
            let expiry = capability_expiry_from_env()?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs();
            let transport = crate::session_worker::transport_key::TransportSecret::existing()?.hmac_key();
            super::manifest_reference::restore(value, &transport, &capability, expiry, now)
        }
        #[cfg(not(unix))]
        anyhow::bail!("worker manifest references are unsupported on this platform")
    } else {
        // An inline manifest that does not decode (a pre-strip delegated
        // manifest with retired fields, or no source) is the typed refusal,
        // exactly as the snapshot reader maps it (P2-R17, P2-I4).
        // Decoded from the raw line, not the parsed value, so a duplicate key
        // is refused too.
        serde_json::from_str(raw).map_err(|_| crate::session_worker::protocol::WorkerManifestUnsupported.into())
    }
}

/// Send the worker's tracing to stderr. Stdout is the IPC channel and must stay
/// clean; the parent reads stderr, redacts it and keeps it in the run's worker
/// log (`sessions_spawn::worker_log`). Before this, the worker installed no
/// subscriber at all and every event was dropped.
fn install_worker_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,rmcp=warn"));
    let subscriber = tracing_subscriber::fmt::Subscriber::builder()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .finish();
    // A subscriber installed earlier (an embedding test harness) stays: the
    // worker has no other sink to report this to, and running unlogged is
    // exactly the state this function replaces.
    let _ = tracing::subscriber::set_global_default(subscriber);
}

pub async fn run_from_stdin(
    task: Option<String>,
    workspace: Option<String>,
    memory_db: Option<String>,
    tools: Option<String>,
    explicit_config_dir: Option<String>,
) -> Result<()> {
    install_worker_tracing();
    let mut raw = String::new();
    std::io::stdin()
        .read_line(&mut raw)
        .context("read worker manifest from stdin")?;

    let manifest: WorkerManifest = match parse_worker_manifest_line(raw.trim()) {
        Ok(value) => value,
        Err(error) => {
            let reason: WorkerRefusalReason =
                refusal::reason_of(&error).unwrap_or(WorkerRefusalReason::ManifestInvalid);
            tracing::error!(
                reason = %reason,
                error = %crate::agent::diagnostics::error_class(&error),
                "session worker refused its manifest"
            );
            let result = WorkerResult {
                denials: Vec::new(),
                ordinary_completion: None,
                operator_completion: None,
                success: false,
                output: String::new(),
                error: Some(format!("{}: Invalid worker manifest JSON: {error:#}", reason.code())),
                tokens_used: None,
                cancelled: false,
            };
            write_worker_result(&result)?;
            return Ok(());
        }
    };

    let parsed_tools = match tools.as_deref() {
        Some(tools_json) => Some(parse_tools_override(tools_json)?),
        None => None,
    };

    if let Err(error) = validate_worker_cli_overrides(
        &manifest,
        task.as_deref(),
        workspace.as_deref(),
        memory_db.as_deref(),
        parsed_tools.as_deref(),
        explicit_config_dir.as_deref(),
    ) {
        let error = refusal::tag(WorkerRefusalReason::ManifestInvalid)(error);
        let reason: WorkerRefusalReason = refusal::classify(&error);
        tracing::error!(
            reason = %reason,
            error = %crate::agent::diagnostics::error_class(&error),
            "session worker refused its overrides"
        );
        let result = WorkerResult {
            denials: Vec::new(),
            ordinary_completion: None,
            operator_completion: None,
            success: false,
            output: String::new(),
            error: Some(refusal::describe(&error)),
            tokens_used: None,
            cancelled: false,
        };
        write_worker_result(&result)?;
        return Ok(());
    }

    let result = match run_manifest(manifest, true, explicit_config_dir.as_deref()).await {
        Ok(result) => result,
        Err(error) => {
            let reason: WorkerRefusalReason = refusal::classify(&error);
            tracing::error!(
                reason = %reason,
                error = %crate::agent::diagnostics::error_class(&error),
                "session worker failed"
            );
            if let Some(failure) = error.downcast_ref::<super::startup_failure::AuthenticatedStartupFailure>() {
                return write_worker_result(failure.envelope());
            }
            WorkerResult {
                denials: Vec::new(),
                ordinary_completion: None,
                operator_completion: None,
                success: false,
                output: String::new(),
                error: Some(refusal::describe(&error)),
                tokens_used: None,
                cancelled: false,
            }
        }
    };

    write_worker_result(&result)
}
