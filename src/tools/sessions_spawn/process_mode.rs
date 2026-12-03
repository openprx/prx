use super::{
    HistoryEntry, OwnedProcessGroup, OwnedProcessPhase, PROCESS_MEMORY_STRATEGY_HYBRID,
    PROCESS_MEMORY_STRATEGY_ISOLATED, PROCESS_MEMORY_STRATEGY_SHARED, ProcessRunControl, ProcessWorkerOutcome,
    SESSION_WORKER_CAP_ENV, SESSION_WORKER_CAP_EXPIRY_ENV, SpawnLineage, SpawnScope, WorkerLog, WorkerSteerPipe,
    build_session_worker_cli_args, build_session_worker_manifest, cleanup_owned_child_after_panic,
    cleanup_process_worker_workspace, copy_dir_recursive, describe_worker_exit, normalize_process_memory_strategy,
    private_worker_memory_db_path, process_terminal, recover_operator_interruption, recover_ordinary_interruption,
    run_spawned_child_lifecycle, shared_worker_memory_db_path, start_kill_and_reap_direct_child,
};
#[cfg(test)]
use super::{TestWorkerExecutable, test_worker_cleanup_error_class, test_worker_process_identity};
use crate::config::AgentCompactionConfig;
use crate::memory::{MemoryEventRecording, MemoryFabric};
use crate::providers;
use anyhow::Context as _;
use std::sync::Arc;
use tokio::sync::RwLock;

/// A process worker that could not be launched: nothing was spawned and no
/// launch was recorded. The run ends with this typed, visible failure instead
/// of waiting for a recovery that has nothing to find.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WorkerLaunchRefused;

impl WorkerLaunchRefused {
    pub(super) const fn code(self) -> &'static str {
        "worker_launch_refused"
    }
}

impl std::fmt::Display for WorkerLaunchRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: the process worker could not be launched", self.code())
    }
}

fn refused(error: impl Into<anyhow::Error>) -> anyhow::Error {
    error.into().context(WorkerLaunchRefused)
}

/// A reaped worker that printed a result without completion evidence: its own
/// unsigned failure (it never reached a sealed completion). The process is gone,
/// so the outcome is final: a failed run carrying the worker's own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WorkerUnverifiedFailure;

impl WorkerUnverifiedFailure {
    pub(super) const fn code(self) -> &'static str {
        "worker_unverified_failure"
    }

    fn outcome(self, result: crate::session_worker::protocol::WorkerResult) -> ProcessWorkerOutcome {
        let detail = result
            .error
            .filter(|error| !error.trim().is_empty())
            .unwrap_or_else(|| "the worker reported no error".to_owned());
        ProcessWorkerOutcome::Finished(crate::session_worker::protocol::WorkerResult {
            denials: Vec::new(),
            ordinary_completion: None,
            operator_completion: None,
            success: false,
            output: String::new(),
            error: Some(format!("{}: {detail}", self.code())),
            tokens_used: None,
            cancelled: false,
        })
    }
}

pub(super) async fn run_sub_agent_process(
    run_id: &str,
    task: &str,
    provider_name: &str,
    model: &str,
    route_hint: Option<&str>,
    route_source_provider: Option<&str>,
    route_credential: Option<&providers::credentials::CredentialRef>,
    route_uses_root_connection: bool,
    direct_uses_root_connection: bool,
    temperature: f64,
    temperature_override: Option<f64>,
    workspace_root: &std::path::Path,
    worker_workspace_root: &std::path::Path,
    agent_identity_dir: Option<&str>,
    agent_system_prompt: Option<&str>,
    skills_selection: Option<&[String]>,
    allowed_tools: &[String],
    keep_workspace: bool,
    scope: Option<&SpawnScope>,
    spawn_depth: usize,
    session_scope_key: &str,
    parent_run_id: Option<&str>,
    agent_id: Option<&str>,
    lineage: &SpawnLineage,
    memory_strategy: &str,
    memory_backend: &str,
    config_dir: &std::path::Path,
    config_generation: &str,
    event_recording: MemoryEventRecording,
    compaction_config: &AgentCompactionConfig,
    channel_excluded_tools: &[String],
    process_control: &ProcessRunControl,
    steer_rx: tokio::sync::mpsc::Receiver<String>,
    history: Arc<RwLock<Vec<HistoryEntry>>>,
    replay_seed: Vec<crate::memory::child_sessions::ChildTurn>,
    progress: Arc<crate::agent::idle::ProgressBeat>,
    source_fabric: Option<&MemoryFabric>,
    source_launch: Option<crate::runtime::operator_spawn::process::ProcessSourceLaunch>,
    batch_id: Option<&str>,
    mailbox: Option<&Arc<dyn crate::session_worker::mailbox_binding::WorkerMailboxFactory>>,
    parent_frames: Option<Arc<dyn crate::agent::live_frames::LiveFrameSink>>,
    approval_relay: Option<crate::session_worker::approval::relay_context::ProcessRelaySeed>,
    #[cfg(test)] test_worker_executable: Option<&TestWorkerExecutable>,
) -> anyhow::Result<ProcessWorkerOutcome> {
    if source_fabric.is_some_and(|fabric| fabric.memory().requires_scoped_execution()) {
        return Err(refused(crate::memory::erasure::Unsupported(
            "process worker cannot preserve scoped memory erasure",
        )));
    }
    let process_generation = source_launch.as_ref().map(|launch| Arc::clone(launch.generation()));
    let ordinary_generation = source_launch
        .as_ref()
        .filter(|launch| launch.is_ordinary())
        .map(|launch| Arc::clone(launch.generation()));
    let operator_generation = source_launch
        .as_ref()
        .filter(|launch| !launch.is_ordinary())
        .map(|launch| Arc::clone(launch.generation()));
    if operator_generation.is_some() && batch_id.is_some() {
        return Err(refused(anyhow::anyhow!(
            "operator process cannot claim model batch provenance"
        )));
    }
    // The strict transport secret `T` for this launch: it seals the capability,
    // the manifest snapshot, every child source record and the launch record.
    // Any error refuses the launch; there is no fallback key.
    let launch_transport_key = crate::session_worker::transport_key::TransportSecret::for_launch()
        .map_err(refused)?
        .hmac_key();
    let source_transport_key = source_launch.as_ref().map(|_| launch_transport_key.clone());
    if let Some(launch) = &source_launch {
        let fabric = source_fabric
            .context("process source fabric missing")
            .map_err(refused)?;
        let issued = launch.source_fabric();
        if fabric.workspace_id() != issued.workspace_id() || !Arc::ptr_eq(&fabric.memory(), &issued.memory()) {
            return Err(refused(anyhow::anyhow!(
                "process source storage differs from captured launch"
            )));
        }
    }
    let logical_workspace_root = process_generation.as_ref().map_or(workspace_root, |generation| {
        generation.effective.workspace_dir.as_path()
    });
    let worker_workspace = worker_workspace_root.join(run_id);
    #[cfg(all(test, unix))]
    {
        if let Some(artifact) = test_worker_executable.filter(|artifact| artifact.protocol.is_some()) {
            use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
            artifact
                .verify()
                .with_context(|| format!("verify session worker executable `{}`", artifact.path.display()))?;
            let home = std::fs::canonicalize(&artifact.private_home)
                .with_context(|| format!("resolve worker private HOME `{}`", artifact.private_home.display()))?;
            let root = std::fs::canonicalize(worker_workspace_root)
                .with_context(|| format!("resolve worker workspace root `{}`", worker_workspace_root.display()))?;
            anyhow::ensure!(
                root != home && root.starts_with(&home),
                "protocol workspace root must be inside owned private HOME"
            );
            for path in [&home, &root] {
                anyhow::ensure!(
                    std::fs::symlink_metadata(path)
                        .with_context(|| format!("inspect worker directory `{}`", path.display()))?
                        .permissions()
                        .mode()
                        & 0o777
                        == 0o700,
                    "protocol HOME and workspace root must be private"
                );
            }
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&worker_workspace)
                .with_context(|| format!("create private worker workspace `{}`", worker_workspace.display()))?;
            anyhow::ensure!(
                std::fs::symlink_metadata(&worker_workspace)
                    .with_context(|| format!("inspect worker workspace `{}`", worker_workspace.display()))?
                    .permissions()
                    .mode()
                    & 0o777
                    == 0o700,
                "protocol worker workspace must be private at creation"
            );
        } else {
            std::fs::create_dir_all(&worker_workspace)
                .with_context(|| format!("create worker workspace `{}`", worker_workspace.display()))?;
        }
    }
    #[cfg(any(not(test), not(unix)))]
    std::fs::create_dir_all(&worker_workspace)
        .with_context(|| format!("create worker workspace `{}`", worker_workspace.display()))
        .map_err(refused)?;
    // Every failure from here until the spawn removes the unused workspace.
    let refused_here = |error: anyhow::Error| {
        cleanup_process_worker_workspace(run_id, &worker_workspace, keep_workspace);
        refused(error)
    };
    let shared_memory_db_path = shared_worker_memory_db_path(logical_workspace_root);
    let worker_memory_db_path = private_worker_memory_db_path(&worker_workspace);
    let normalized_memory_strategy = normalize_process_memory_strategy(memory_strategy).map_err(refused_here)?;
    let logical_workspace_id = process_generation.as_ref().map_or_else(
        || {
            source_fabric.map_or_else(
                || logical_workspace_root.to_string_lossy().into_owned(),
                |fabric| fabric.workspace_id().to_owned(),
            )
        },
        |generation| generation.effective.workspace_id().into_owned(),
    );
    let (memory_db_path, memory_workspace_id) = match normalized_memory_strategy {
        PROCESS_MEMORY_STRATEGY_SHARED => (shared_memory_db_path.clone(), logical_workspace_id),
        PROCESS_MEMORY_STRATEGY_ISOLATED | PROCESS_MEMORY_STRATEGY_HYBRID => (
            worker_memory_db_path.clone(),
            worker_workspace.to_string_lossy().to_string(),
        ),
        other => {
            return Err(refused_here(anyhow::anyhow!(
                "invalid normalized process memory strategy '{other}'"
            )));
        }
    };

    let identity_dir = if let Some(identity_dir) = agent_identity_dir {
        let source_identity = workspace_root.join(identity_dir);
        if source_identity.is_dir() {
            let copied_identity_dir = worker_workspace.join("identity");
            copy_dir_recursive(&source_identity, &copied_identity_dir)
                .with_context(|| {
                    format!(
                        "copy worker identity `{}` to `{}`",
                        source_identity.display(),
                        copied_identity_dir.display()
                    )
                })
                .map_err(refused_here)?;
            Some("identity".to_string())
        } else {
            tracing::warn!(path = %source_identity.display(), "configured agent identity directory is missing or is not a directory");
            None
        }
    } else {
        None
    };

    // FIX-P0-36: build the manifest with an empty capability first, then seal
    // it with an HMAC bound to the run id, an absolute expiry, and a digest of
    // the manifest contents. A leaked capability token therefore cannot be
    // replayed for a different run, after expiry, or with a tampered manifest.
    let (mut manifest, _, capability_expiry, mut mailbox_binding) = build_session_worker_manifest(
        run_id,
        task,
        provider_name,
        model,
        route_hint,
        route_source_provider,
        route_credential,
        route_uses_root_connection,
        direct_uses_root_connection,
        temperature,
        temperature_override,
        worker_workspace.clone(),
        memory_db_path,
        memory_workspace_id,
        normalized_memory_strategy,
        memory_backend,
        shared_memory_db_path,
        worker_memory_db_path,
        config_dir.to_path_buf(),
        config_generation,
        agent_id,
        agent_system_prompt,
        skills_selection,
        event_recording,
        allowed_tools,
        identity_dir,
        scope,
        lineage,
        spawn_depth,
        session_scope_key,
        parent_run_id,
        compaction_config,
        channel_excluded_tools,
        source_launch,
        &launch_transport_key,
        mailbox,
    )
    .map_err(refused_here)?;

    // Sealed before the manifest HMAC below: the switch is on only for an
    // authenticated pipe, below Full, with a relay built from the caller.
    let approval_relay = approval_relay.and_then(|relay| relay.arm(mailbox_binding.as_ref(), &mut manifest));
    // The stored turns keep their event ids, so the worker can open them
    // through `open_turn`; without them the display copy is the seed.
    manifest.seed_history = if replay_seed.is_empty() {
        history
            .read()
            .await
            .iter()
            .filter(|entry| entry.role != "system")
            .map(|entry| crate::memory::child_sessions::ChildTurn {
                role: entry.role.clone(),
                content: entry.content.clone(),
                timestamp: entry.timestamp,
                event_id: None,
            })
            .collect()
    } else {
        replay_seed.into_iter().filter(|turn| turn.role != "system").collect()
    };
    let sealed_capability = super::compute_worker_capability_with_key(
        &launch_transport_key,
        &manifest.run_id,
        capability_expiry,
        &super::manifest_signing_payload(&manifest)?,
    );
    manifest.parent_capability = Some(sealed_capability.clone());

    if let Some(reason) = process_control.termination_reason() {
        cleanup_process_worker_workspace(run_id, &worker_workspace, keep_workspace);
        return Ok(ProcessWorkerOutcome::Terminated {
            reason,
            usage: Vec::new(),
        });
    }

    #[cfg(not(test))]
    let executable = std::env::current_exe()
        .context("resolve the current executable for the session worker child")
        .map_err(refused_here)?;
    #[cfg(test)]
    let executable = if let Some(artifact) = test_worker_executable {
        artifact
            .verify()
            .with_context(|| format!("verify session worker executable `{}`", artifact.path.display()))?;
        artifact.path.clone()
    } else {
        std::env::current_exe().context("resolve the current executable path for the session worker child")?
    };
    let cli_args = build_session_worker_cli_args(&manifest).map_err(refused_here)?;
    let mut command = tokio::process::Command::new(executable);
    #[cfg(test)]
    if let Some(artifact) = test_worker_executable {
        // The outer guarded runner remains responsible for OS filesystem/network
        // confinement. Do not launch this ignored AUT outside that guard.
        command
            .env_clear()
            .env("HOME", &artifact.private_home)
            .env("PATH", "/usr/bin:/bin");
    }
    command.env(SESSION_WORKER_CAP_ENV, &sealed_capability);
    command.env(SESSION_WORKER_CAP_EXPIRY_ENV, capability_expiry.to_string());
    command
        .args(cli_args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);

    #[cfg(unix)]
    let mut prepared_manifest = crate::session_worker::manifest_reference::PreparedManifest::prepare(
        &manifest,
        &launch_transport_key,
        capability_expiry,
    )
    .with_context(|| {
        format!(
            "prepare worker manifest snapshot in `{}`",
            manifest.workspace_dir.display()
        )
    })
    .map_err(refused_here)?;
    #[cfg(unix)]
    let payload = prepared_manifest.line().to_owned();
    #[cfg(not(unix))]
    let payload = serde_json::to_string(&manifest)?;
    #[cfg(test)]
    let protocol = test_worker_executable.and_then(|artifact| artifact.protocol.as_deref());
    #[cfg(test)]
    if let Some(control) = protocol {
        control.claim()?;
        control.check_serialized_precondition(&payload)?;
    }
    // The worker's stderr (its tracing output and anything it prints when it
    // dies at start) is kept in a private per-run file under the state
    // directory. A log that cannot be created never stops the worker.
    let worker_log = match WorkerLog::create(&manifest.config_dir, run_id) {
        Ok(log) => {
            tracing::info!(run_id, worker_log = %log.path().display(), "process worker log");
            Some(log)
        }
        Err(error) => {
            tracing::warn!(run_id, error = %crate::agent::diagnostics::error_class(&error), "process worker log unavailable");
            None
        }
    };
    let mut child = command
        .spawn()
        .with_context(|| {
            format!(
                "spawn session worker child `{}` (cwd {})",
                command.as_std().get_program().to_string_lossy(),
                std::env::current_dir().map_or_else(|_| "<unavailable>".to_owned(), |dir| dir.display().to_string())
            )
        })
        .map_err(refused_here)?;
    if let Some(binding) = mailbox_binding.as_mut() {
        binding.spawned();
    }

    #[cfg(unix)]
    prepared_manifest.mark_spawned();
    #[cfg(test)]
    if let Some(control) = protocol {
        let mut diagnostic = control.diagnostic.lock();
        diagnostic.spawned = true;
        diagnostic.pid = child.id();
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            let (pgid, start, class) = test_worker_process_identity(pid);
            diagnostic.actual_pgid = pgid;
            diagnostic.start_identity = start;
            diagnostic.identity_class = Some(class);
        }
    }
    // Ledger row for the worker process itself, carrying the process group so a
    // kill reaches anything the worker forks. Its parent resolves to the
    // sub-agent row, because this future runs inside that row's scope.
    #[cfg(unix)]
    let worker_pgid = child
        .id()
        .and_then(|pid| i32::try_from(pid).ok())
        .filter(|pid| *pid > 0);
    #[cfg(not(unix))]
    let worker_pgid: Option<i32> = None;
    let mut worker_registration = crate::runtime::registry::register_process(
        &format!("{}{run_id}", crate::runtime::registry::WORKER_PROCESS_LABEL_PREFIX),
        child.id(),
        worker_pgid,
    );
    #[cfg(test)]
    if let Some(control) = protocol {
        control.diagnostic.lock().registry_id = Some(worker_registration.id().raw());
    }
    let mut process_group = match OwnedProcessGroup::from_child(&child) {
        Ok(group) => group,
        Err(error) => {
            let status = start_kill_and_reap_direct_child(&mut child)
                .await
                .map_err(|cleanup_error| {
                    anyhow::anyhow!("{error:#}; direct-child cleanup failed: {cleanup_error:#}")
                })?;
            #[cfg(not(test))]
            let _ = status;
            #[cfg(test)]
            if let Some(control) = protocol {
                control.observe_reap_status(status);
            }
            worker_registration.mark_reaped();
            if let Some(binding) = mailbox_binding.as_mut() {
                binding.joined();
            }
            #[cfg(test)]
            if let Some(control) = protocol {
                control.diagnostic.lock().registration_marked_reaped = true;
            }
            #[cfg(unix)]
            prepared_manifest.close().with_context(|| {
                format!("close worker manifest snapshot in `{}`", manifest.workspace_dir.display())
            }).map_err(|cleanup_error| {
                anyhow::anyhow!(
                    "session-worker process group setup failed: {error:#}; snapshot cleanup failed: {cleanup_error:#}"
                )
            })?;
            cleanup_process_worker_workspace(run_id, &worker_workspace, keep_workspace);
            return Err(error);
        }
    };
    // The registry cascade ends the groups the worker reports, like the
    // owner's own termination does.
    crate::runtime::registry::attach_worker_groups(worker_registration.id(), Arc::clone(&process_group.worker_groups));
    // The run keeps them after it finishes, for a later kill of the finished run.
    process_control.record_worker_groups(Arc::clone(&process_group.worker_groups));
    #[cfg(test)]
    if let Some(control) = protocol {
        process_group.termination_calls = Some(Arc::clone(&control.termination_calls));
        process_group.protocol_diagnostic = Some(Arc::clone(&control.diagnostic));
    }
    let owned_phase = async {
        // Anything that refuses the launch after the spawn leaves its reason in
        // the worker's log before the worker is torn down: there is no worker
        // output to capture then, and an empty log would say nothing.
        let mut worker_log = worker_log;
        let launch_recorded: anyhow::Result<()> = async {
            if let Some(generation) = &ordinary_generation {
                process_terminal::ordinary::launch::persist(
                    source_fabric.context("ordinary launch source storage missing")?,
                    &manifest,
                    generation,
                    source_transport_key
                        .as_ref()
                        .context("ordinary launch transport key missing")?,
                    child.id().context("ordinary worker PID unavailable before launch")?,
                    batch_id,
                )
                .await?;
            }
            if let Some(generation) = &operator_generation {
                process_terminal::operator::launch::persist(
                    source_fabric.context("operator launch source storage missing")?,
                    &manifest,
                    generation,
                    source_transport_key
                        .as_ref()
                        .context("operator launch transport key missing")?,
                    child.id().context("operator worker PID unavailable before launch")?,
                )
                .await?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = launch_recorded {
            if let Some(log) = worker_log.as_mut() {
                let reason = crate::session_worker::refusal::reason_of(&error).map_or(
                    "launch_record_failed",
                    crate::session_worker::refusal::WorkerRefusalReason::code,
                );
                log.note(&format!("launch refused before the worker started: reason={reason}"))
                    .await;
            }
            return Err(error);
        }
        #[cfg(test)]
        if let Some(control) = protocol {
            if operator_generation.is_some() {
                control.diagnostic.lock().launch_persisted = true;
            }
            anyhow::ensure!(
                operator_generation.is_some()
                    && manifest.operator_source.is_some()
                    && manifest.memory_event_recording.enabled
                    && manifest.memory_event_recording.record_user_messages,
                "stdin protocol control requires a recorded operator launch"
            );
            let artifact = test_worker_executable.context("worker protocol artifact missing")?;
            let home = std::fs::canonicalize(&artifact.private_home)
                .with_context(|| format!("resolve worker private HOME `{}`", artifact.private_home.display()))?;
            let config_dir = std::fs::canonicalize(&manifest.config_dir)
                .with_context(|| format!("resolve worker config directory `{}`", manifest.config_dir.display()))?;
            anyhow::ensure!(
                config_dir != home && config_dir.starts_with(&home),
                "protocol config must be inside owned private HOME"
            );
            let config_path = config_dir.join("config.toml");
            anyhow::ensure!(
                std::fs::symlink_metadata(&config_path)
                    .with_context(|| format!("inspect worker config `{}`", config_path.display()))?
                    .file_type()
                    .is_file(),
                "protocol config must be a regular file"
            );
            std::fs::remove_file(&config_path)
                .with_context(|| format!("remove worker config `{}`", config_path.display()))?;
        }
        let mut frames = mailbox_binding.as_mut().and_then(|binding| binding.frames.take());
        let relay = match (approval_relay, frames.as_mut()) {
            (Some(armed), Some(frames)) => Some(armed.attach(frames, Arc::clone(&progress))),
            _ => None,
        };
        let lifecycle = run_spawned_child_lifecycle(
            &mut child,
            &mut process_group,
            &payload,
            process_control,
            Some(WorkerSteerPipe {
                frames,
                steer_rx,
                history,
                run_id: run_id.to_string(),
            }),
            Some(progress),
            worker_log,
            #[cfg(test)]
            false,
            #[cfg(test)]
            protocol,
        );
        match relay {
            Some(relay) => {
                // A cancel or kill request ends every approval wait at once.
                let phase = relay.guard(process_control.termination_requested(), lifecycle).await;
                relay.cancel_all();
                phase
            }
            None => lifecycle.await,
        }
    }
    .await;
    // Confirm the leader's reap only on branches with actual cleanup evidence.
    // Failed cleanup keeps the process ledger row and workspace available for
    // recovery; a returned lifecycle result alone is not acknowledgement.
    let owned_phase = match owned_phase {
        Ok(phase) => phase,
        Err(error) => {
            let cleanup = cleanup_owned_child_after_panic(
                &mut child,
                &mut process_group,
                #[cfg(test)]
                false,
            )
            .await;
            #[cfg(test)]
            if let Some(control) = protocol {
                let mut diagnostic = control.diagnostic.lock();
                diagnostic.lifecycle_class = Some("lifecycle_error");
                diagnostic.panic_cleanup_class = Some(match &cleanup {
                    Ok(()) => "cleanup_returned_ok",
                    Err(error) => test_worker_cleanup_error_class(error),
                });
            }
            cleanup.map_err(|cleanup_error| {
                anyhow::anyhow!("session-worker lifecycle failed: {error:#}; cleanup failed: {cleanup_error:#}")
            })?;
            worker_registration.mark_reaped();
            if let Some(binding) = mailbox_binding.as_mut() {
                binding.joined();
            }
            #[cfg(test)]
            if let Some(control) = protocol {
                control.diagnostic.lock().registration_marked_reaped = true;
            }
            #[cfg(unix)]
            prepared_manifest
                .close()
                .with_context(|| {
                    format!(
                        "close worker manifest snapshot in `{}`",
                        manifest.workspace_dir.display()
                    )
                })
                .map_err(|cleanup_error| {
                    anyhow::anyhow!(
                        "session-worker lifecycle failed: {error:#}; snapshot cleanup failed: {cleanup_error:#}"
                    )
                })?;
            cleanup_process_worker_workspace(run_id, &worker_workspace, keep_workspace);
            return Err(error);
        }
    };
    let stop = super::requested_stop::requested_stop_reason(process_control, worker_registration.kill_requested());
    let (status, stdout, stderr) = match owned_phase {
        OwnedProcessPhase::Exited { status, stdout, stderr } => {
            worker_registration.mark_reaped();
            if let Some(binding) = mailbox_binding.as_mut() {
                binding.joined();
            }
            #[cfg(test)]
            if let Some(control) = protocol {
                control.diagnostic.lock().registration_marked_reaped = true;
            }
            #[cfg(unix)]
            prepared_manifest.close().with_context(|| {
                format!(
                    "close worker manifest snapshot in `{}`",
                    manifest.workspace_dir.display()
                )
            })?;
            (status, stdout, stderr)
        }
        OwnedProcessPhase::Terminated(reason) => {
            worker_registration.mark_reaped();
            if let Some(binding) = mailbox_binding.as_mut() {
                binding.joined();
            }
            #[cfg(test)]
            if let Some(control) = protocol {
                control.diagnostic.lock().registration_marked_reaped = true;
            }
            #[cfg(unix)]
            prepared_manifest.close().with_context(|| {
                format!(
                    "close worker manifest snapshot in `{}`",
                    manifest.workspace_dir.display()
                )
            })?;
            if let Some(generation) = &ordinary_generation {
                let recovered = recover_ordinary_interruption(
                    source_fabric.context("ordinary interrupted source storage missing")?,
                    &manifest,
                    generation,
                    source_transport_key
                        .as_ref()
                        .context("ordinary interruption transport key missing")?,
                    reason,
                )
                .await;
                cleanup_process_worker_workspace(run_id, &worker_workspace, keep_workspace);
                return super::requested_stop::settle_requested_stop(run_id, recovered, stop.as_deref());
            }
            if let Some(generation) = &operator_generation {
                let recovered = recover_operator_interruption(
                    source_fabric.context("operator interrupted source storage missing")?,
                    &manifest,
                    generation,
                    source_transport_key
                        .as_ref()
                        .context("operator interruption transport key missing")?,
                    reason,
                )
                .await;
                cleanup_process_worker_workspace(run_id, &worker_workspace, keep_workspace);
                return super::requested_stop::settle_requested_stop(run_id, recovered, stop.as_deref());
            }
            cleanup_process_worker_workspace(run_id, &worker_workspace, keep_workspace);
            return Ok(ProcessWorkerOutcome::Terminated {
                reason,
                usage: Vec::new(),
            });
        }
        OwnedProcessPhase::TerminationFailed(error) => {
            tracing::warn!(
                run_id,
                "worker cleanup unconfirmed; retaining process record and workspace"
            );
            return Ok(ProcessWorkerOutcome::TerminationFailed(error));
        }
    };
    let stdout_raw = String::from_utf8_lossy(&stdout).trim().to_string();
    let stderr_raw = String::from_utf8_lossy(&stderr).trim().to_string();
    let outcome = classify_worker_output(status, &stdout_raw, &stderr_raw);
    #[cfg(all(test, unix))]
    if let (Some(artifact), Ok(ProcessWorkerOutcome::Finished(result))) = (test_worker_executable, &outcome) {
        if !result.success {
            if let Some(error) = result.error.as_deref() {
                // Diagnostic only for the explicitly attested local AUT. Keep
                // unsigned failure evidence private; it grants no authority.
                let retained = (|| -> anyhow::Result<()> {
                    use std::io::Write as _;
                    use std::os::unix::fs::OpenOptionsExt as _;
                    anyhow::ensure!(
                        std::fs::symlink_metadata(&artifact.private_home)
                            .with_context(|| format!(
                                "inspect worker diagnostic HOME `{}`",
                                artifact.private_home.display()
                            ))?
                            .file_type()
                            .is_dir(),
                        "worker diagnostic home is not an owned directory"
                    );
                    let redacted = crate::agent::terminal::redact_persisted_text(error);
                    let bounded: String = redacted.chars().take(4096).collect();
                    let diagnostic_path = artifact.private_home.join("unsigned-worker-error.txt");
                    let mut file = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&diagnostic_path)
                        .with_context(|| format!("create worker diagnostic `{}`", diagnostic_path.display()))?;
                    file.write_all(bounded.as_bytes())
                        .with_context(|| format!("write worker diagnostic `{}`", diagnostic_path.display()))?;
                    file.sync_all()
                        .with_context(|| format!("sync worker diagnostic `{}`", diagnostic_path.display()))?;
                    Ok(())
                })();
                if retained.is_err() {
                    tracing::warn!("owned worker unsigned-error diagnostic could not be retained");
                }
            }
        }
    }
    // Empty stdout is the only case converted below, so note it before recovery.
    let silent_exit = matches!(outcome, Ok(ProcessWorkerOutcome::ExitedWithoutResult(_))).then_some(status);
    let outcome = async {
        // A cleanup-confirmed worker can exit after journaling but before its
        // stdout result reaches the parent. Reuse its exact launch authority.
        if let Some(generation) = &ordinary_generation {
            let interruption = match &outcome {
                Ok(ProcessWorkerOutcome::ExitedWithoutResult(detail)) => Some(detail.clone()),
                Err(_) => Some("worker output was invalid or conflicted with its exit status".to_owned()),
                _ => None,
            };
            if let Some(detail) = interruption {
                return recover_ordinary_interruption(
                    source_fabric.context("ordinary interrupted source storage missing")?,
                    &manifest,
                    generation,
                    source_transport_key
                        .as_ref()
                        .context("ordinary interruption transport key missing")?,
                    detail,
                )
                .await;
            }
        }
        if let Some(generation) = &operator_generation {
            let interruption = match &outcome {
                Ok(ProcessWorkerOutcome::ExitedWithoutResult(detail)) => Some(detail.clone()),
                Err(_) => Some("worker output was invalid or conflicted with its exit status".to_owned()),
                _ => None,
            };
            if let Some(detail) = interruption {
                return recover_operator_interruption(
                    source_fabric.context("operator interrupted source storage missing")?,
                    &manifest,
                    generation,
                    source_transport_key
                        .as_ref()
                        .context("operator interruption transport key missing")?,
                    detail,
                )
                .await;
            }
        }
        match outcome? {
            ProcessWorkerOutcome::UnverifiedStartupFailure(envelope) => {
                anyhow::ensure!(
                    ordinary_generation.is_none(),
                    "startup failure requires the original operator launch"
                );
                let generation = operator_generation
                    .as_ref()
                    .context("operator startup generation missing")?;
                let key = source_transport_key
                    .as_ref()
                    .context("operator startup transport key missing")?;
                // Authenticate the retained launch snapshot, not mutable post-launch disk state.
                process_terminal::operator::verify_startup_failure(
                    source_fabric.context("operator startup source storage missing")?,
                    &manifest,
                    generation,
                    key,
                    &envelope,
                )
                .await?;
                // This branch is reached only after OwnedProcessPhase::Exited and
                // mark_reaped above; terminated/unconfirmed owners return earlier.
                Ok(ProcessWorkerOutcome::VerifiedStartupFailure(envelope.result))
            }
            ProcessWorkerOutcome::Finished(result)
                if (ordinary_generation.is_some() && result.ordinary_completion.is_none())
                    || (operator_generation.is_some() && result.operator_completion.is_none()) =>
            {
                tracing::warn!(run_id, "process worker ended without completion evidence");
                Ok(WorkerUnverifiedFailure.outcome(result))
            }
            ProcessWorkerOutcome::Finished(result) => {
                if let Some(generation) = &ordinary_generation {
                    let mut verified = process_terminal::ordinary::verify(
                        source_fabric.context("ordinary process source storage missing")?,
                        &manifest,
                        generation,
                        source_transport_key
                            .as_ref()
                            .context("ordinary process transport key missing")?,
                        result,
                    )
                    .await?;
                    verified.confirm_reaped(run_id)?;
                    if let Some(frames) = &parent_frames {
                        for denial in &verified.result.denials {
                            frames.child_denial(&denial.tool, run_id, denial.rf_cause());
                        }
                    }
                    Ok(ProcessWorkerOutcome::OrdinaryVerifiedFinished(verified))
                } else if let Some(generation) = &operator_generation {
                    let mut verified = process_terminal::operator::verify(
                        source_fabric.context("operator process source storage missing")?,
                        &manifest,
                        generation,
                        source_transport_key
                            .as_ref()
                            .context("operator process transport key missing")?,
                        result,
                    )
                    .await?;
                    verified.confirm_reaped(run_id)?;
                    if let Some(frames) = &parent_frames {
                        for denial in &verified.result.denials {
                            frames.child_denial(&denial.tool, run_id, denial.rf_cause());
                        }
                    }
                    Ok(ProcessWorkerOutcome::OperatorVerifiedFinished(verified))
                } else {
                    anyhow::ensure!(
                        result.ordinary_completion.is_none() && result.operator_completion.is_none(),
                        "ordinary worker completion requires its authenticated verifier"
                    );
                    Ok(ProcessWorkerOutcome::Finished(result))
                }
            }
            other => Ok(other),
        }
    }
    .await;
    let outcome = super::requested_stop::settle_requested_stop(run_id, outcome, stop.as_deref());
    // Read late: a stop requested while recovery ran must not be misread as a crash.
    let unrequested =
        stop.is_none() && process_control.termination_reason().is_none() && !worker_registration.kill_requested();
    let outcome =
        super::unrequested_exit::settle_unrequested_exit(run_id, outcome, silent_exit.filter(|_| unrequested));
    // The leader is confirmed reaped here, including decode/verification
    // failures. Unconfirmed cleanup branches above retain their workspace.
    cleanup_process_worker_workspace(run_id, &worker_workspace, keep_workspace);
    outcome.with_context(|| {
        format!(
            "collect worker result and completion journal for run {run_id} in {} (config {}, memory {})",
            manifest.workspace_dir.display(),
            manifest.config_dir.display(),
            manifest.memory_db_path.display()
        )
    })
}

/// Turn "the worker process is gone, here is what it left on its pipes" into a
/// run outcome.
///
/// Split out from [`run_sub_agent_process`] because this is the whole of the
/// process-mode liveness contract and it must be testable against a real
/// SIGKILLed child without standing up a manifest, a workspace and a config
/// directory first.
pub(super) fn classify_worker_output(
    status: std::process::ExitStatus,
    stdout_raw: &str,
    stderr_raw: &str,
) -> anyhow::Result<ProcessWorkerOutcome> {
    // EOF without a result line. A closed pipe is the *only* thing the parent
    // observes when the worker is OOM-killed, SIGKILLed, or segfaults, so it has
    // to be mapped to a terminal state right here — no later event is coming,
    // and there is no wall clock in this runtime that would eventually give up.
    //
    // MUTATION GUARD: delete this branch and a killed worker falls through to
    // the decode error below, which is still terminal but no longer names the
    // fault; delete the whole classification and the run stays `Running`
    // forever, which is the bug this exists for.
    if stdout_raw.is_empty() {
        return Ok(ProcessWorkerOutcome::ExitedWithoutResult(describe_worker_exit(
            status, stderr_raw,
        )));
    }

    let envelope: crate::session_worker::startup_failure::WorkerOutput =
        serde_json::from_str(stdout_raw).map_err(|error| {
            anyhow::anyhow!(
                "Failed to parse session-worker output: {error}; status={:?}; stderr={stderr_raw}",
                status.code(),
            )
        })?;

    if envelope.authenticated_startup_failure.is_some() {
        anyhow::ensure!(status.success(), "startup failure envelope requires clean owned exit");
        return Ok(ProcessWorkerOutcome::UnverifiedStartupFailure(envelope));
    }
    let parsed = envelope.result;
    if !status.success() && parsed.success {
        return Err(anyhow::anyhow!(
            "session-worker exited with status {:?} despite success result",
            status.code()
        ));
    }

    Ok(ProcessWorkerOutcome::Finished(parsed))
}
