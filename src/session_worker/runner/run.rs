use super::capability::AuthenticatedWorkerTransport;
#[cfg(test)]
use super::capability::{
    authenticate_worker_capability_with_key, compute_worker_capability_with_key, manifest_signing_payload,
};
use super::context::{
    boxed_worker_segments, record_hybrid_worker_draft_if_needed, with_manifest_spawn_context,
    worker_message_event_scope,
};
use super::paths::normalized_worker_memory_strategy;
use super::prompt::{build_worker_system_prompt, build_worker_system_prompt_with_skills};
use super::provider::{worker_credentials, worker_spawn_tool};
use super::steering::run_segments_with_controls;
use super::tools::{select_tools_for_manifest, verify_worker_orchestration_tool_names};
use super::validate::validate_parent_memory_backend;
use crate::agent::document_ingest::DocumentIngestRuntime;
use crate::agent::turn_contracts::ScopeContext;
use crate::agent::turn_engine::run_turn;
use crate::config::Config;
use crate::hooks::HookManager;
use crate::memory::{Memory, MemoryFabric};
use crate::observability::NoopObserver;
use crate::providers::{ChatMessage, Provider};
use crate::runtime;
use crate::runtime::child_source::completion::ChildCompletionPort;
use crate::security::policy::ResourceRiskLevel;
use crate::security::{SecurityPolicy, SideEffectGate};
use crate::session_worker::protocol::{WorkerManifest, WorkerResult, config_source_generation};
use crate::session_worker::refusal::{self, WorkerRefusalReason};
use crate::tools;
use crate::tools::sessions_spawn::steering_instruction;
use anyhow::{Context, Result};
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
pub(super) async fn run_validated_manifest(
    mut manifest: WorkerManifest,
    steer_rx: Option<tokio::sync::mpsc::Receiver<String>>,
    explicit_config_dir: Option<&str>,
) -> Result<WorkerResult> {
    anyhow::ensure!(
        manifest.ordinary_source.is_none() && manifest.operator_source.is_none(),
        "worker source requires authenticated transport"
    );
    // Existing direct fixtures use the real full-manifest verifier with an
    // isolated fixture key, rather than bypassing transport with None.
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, b"prx_worker_transport_fixture_key");
    let payload = manifest_signing_payload(&manifest)?;
    let capability = compute_worker_capability_with_key(&key, &manifest.run_id, 300, &payload);
    manifest.parent_capability = Some(capability.clone());
    let transport = authenticate_worker_capability_with_key(&manifest, Some(&capability), 300, 0, key)?;
    run_authenticated_manifest(manifest, steer_rx, None, explicit_config_dir, Some(transport)).await
}

/// A segment ends as cancelled when its token fired or its loop was cancelled,
/// for example by a cancelled relayed approval.
fn loop_cancelled(error: &anyhow::Error, cancel: &CancellationToken) -> bool {
    cancel.is_cancelled() || crate::agent::turn_contracts::is_tool_loop_cancelled(error)
}

pub(super) async fn run_authenticated_manifest(
    manifest: WorkerManifest,
    steer_rx: Option<tokio::sync::mpsc::Receiver<String>>,
    mailbox_rx: Option<crate::session_worker::mailbox::WorkerMailboxInbox>,
    explicit_config_dir: Option<&str>,
    transport: Option<AuthenticatedWorkerTransport>,
) -> Result<WorkerResult> {
    let parent = crate::runtime::turn_cleanup::current_tracker();
    let cleanup = crate::runtime::turn_cleanup::CleanupScope::new(parent.as_ref(), CancellationToken::new())?;
    let workspace = manifest.workspace_dir.clone();
    let config_dir = manifest.config_dir.clone();
    let memory_db = manifest.memory_db_path.clone();
    // The worker's own run descends from the root its sealed manifest names.
    let inherited_root = crate::memory::write_provenance::InheritedRoot::new(
        manifest.parent_run_id.as_deref(),
        manifest.root_run_id.as_deref(),
    );
    let prepared = cleanup
        .run(crate::memory::write_provenance::scope_inherited_root(
            inherited_root,
            owned_worker_future(manifest, steer_rx, mailbox_rx, explicit_config_dir, transport),
        ))
        .await
        .with_context(|| {
            format!(
                "run and clean up worker in {} (config {}, memory {})",
                workspace.display(),
                config_dir.display(),
                memory_db.display()
            )
        })?;
    if let Some(authority) = prepared.ordinary_completion {
        crate::session_worker::completion::persist_ordinary(&authority, &prepared.result)
            .await
            .with_context(|| {
                format!(
                    "persist ordinary worker completion journal in {}",
                    authority.source_fabric().workspace_id()
                )
            })?;
    }
    if let Some(authority) = prepared.operator_completion {
        crate::session_worker::completion::persist_operator(&authority, &prepared.result)
            .await
            .with_context(|| {
                format!(
                    "persist operator worker completion journal in {}",
                    authority.source_fabric().workspace_id()
                )
            })?;
    }
    Ok(prepared.result)
}

struct PreparedWorkerResult {
    _operator_lifetime: Option<crate::runtime::child_source::operator_process::OperatorProcessLifetime>,
    operator_completion: Option<Arc<crate::runtime::child_source::operator_process::OperatorProcessAuthority>>,
    _ordinary_lifetime: Option<crate::runtime::child_source::ordinary_process::OrdinaryProcessLifetime>,
    result: WorkerResult,
    ordinary_completion: Option<Arc<crate::runtime::child_source::ordinary_process::OrdinaryProcessAuthority>>,
}

/// The level a worker runs at: the level its parent put in the manifest call
/// context. It is not derived from this process's configuration, and it must
/// equal the level sealed into the child scope or operator publication. A
/// level above Main's is accepted only when it is the level the named agent's
/// configuration derives.
fn worker_call_level(
    config: &Config,
    manifest: &WorkerManifest,
    call: &crate::session_worker::protocol::WorkerCallContext,
    ordinary: Option<&crate::runtime::child_source::ordinary_process::OrdinaryProcessSnapshots>,
    operator: Option<&crate::runtime::operator_spawn::process::OperatorProcessSnapshots>,
) -> Result<crate::security::AutonomyLevel> {
    let parent_level = ordinary.map_or(config.autonomy.level, |ordinary| {
        ordinary.scope.gate_inputs().1.authority.level
    });
    let named = crate::security::agent_level::named_child_level(config, manifest.agent_id.as_deref(), parent_level);
    let level = if let Some(ordinary) = ordinary {
        let scope = ordinary.scope.gate_inputs().0;
        anyhow::ensure!(
            scope.agent_level.is_none() || scope.agent_level == named,
            "session-worker named-agent level differs from its configuration"
        );
        scope.authority.level
    } else {
        operator
            .context("session-worker sealed level source missing")?
            .publication
            .level()
    };
    anyhow::ensure!(
        level <= config.autonomy.level || named == Some(level),
        "session-worker sealed level exceeds its configuration"
    );
    anyhow::ensure!(
        call.level == level,
        "session-worker call context level differs from its sealed scope"
    );
    Ok(call.level)
}

fn worker_source_workspace(manifest: &WorkerManifest) -> Result<&str> {
    match (&manifest.ordinary_source, &manifest.operator_source) {
        (Some(source), None) => Ok(source.parent_constraints.workspace.as_str()),
        (None, Some(source)) => Ok(source.publication.workspace.as_str()),
        _ => Err(crate::session_worker::protocol::WorkerManifestUnsupported.into()),
    }
}

/// Decision source and settlement storage belong to the logical parent
/// workspace, independently of the worker's private execution memory.
fn worker_decision_fabric(
    manifest: &WorkerManifest,
    generation: &crate::config::ConfigGeneration,
    execution_fabric: &MemoryFabric,
) -> Result<MemoryFabric> {
    let parent_workspace = worker_source_workspace(manifest)?;
    let config = &generation.effective;
    anyhow::ensure!(
        config.workspace_id() == parent_workspace
            && manifest.runtime_config_generation_id == Some(generation.id.0)
            && manifest.runtime_config_source_revision.as_deref()
                == Some(generation.source_revision.fingerprint_sha256.as_str()),
        "worker decision storage differs from verified configuration"
    );
    if normalized_worker_memory_strategy(manifest)? == "shared_fabric" {
        anyhow::ensure!(
            execution_fabric.workspace_id() == parent_workspace,
            "shared worker memory differs from parent workspace"
        );
        return Ok(execution_fabric.clone());
    }
    // Keep execution tools on their existing private SQLite memory. Source
    // verification uses the parent's configured backend and ACL bindings.
    let memory: Arc<dyn Memory> = Arc::from(crate::memory::create_memory_with_storage_and_routes_with_acl(
        &config.memory,
        &config.embedding_routes_with_references(),
        Some(&config.storage.provider.config),
        &config.workspace_dir,
        crate::memory::EmbeddingRootCredential::from_config(config),
        &config.identity_bindings,
        &config.user_policies,
    )?);
    Ok(MemoryFabric::new(memory, parent_workspace).with_event_recording(manifest.memory_event_recording))
}

enum WorkerSegmentSource {
    Operator {
        sequence: tokio::sync::Mutex<crate::runtime::child_source::operator_process::OperatorProcessSegments>,
        authority: Arc<crate::runtime::child_source::operator_process::OperatorProcessAuthority>,
    },
    Ordinary {
        sequence: tokio::sync::Mutex<crate::runtime::child_source::ordinary_process::OrdinaryProcessSegments>,
        authority: Arc<crate::runtime::child_source::ordinary_process::OrdinaryProcessAuthority>,
    },
}

struct WorkerChildSegments {
    source: WorkerSegmentSource,
    service: Arc<crate::runtime::turn_publication::TurnRuntimeService>,
    /// The worker publication's runtime holder (R26): every segment turn must
    /// open its runtime context from this holder. The service stays until
    /// Part 2.
    runtime: Arc<crate::runtime::turn_context::TurnRuntimeHolder>,
    completion: ChildCompletionPort,
    fabric: MemoryFabric,
    owner: Arc<crate::runtime::turn_cleanup::CleanupTracker>,
}

impl WorkerChildSegments {
    async fn recorded_count(&self) -> u64 {
        match &self.source {
            WorkerSegmentSource::Ordinary { sequence, .. } => sequence.lock().await.recorded_count(),
            WorkerSegmentSource::Operator { sequence, .. } => sequence.lock().await.recorded_count(),
        }
    }

    async fn admit(
        &self,
        input: &str,
        cancel: &CancellationToken,
        acknowledgement: tokio::sync::oneshot::Receiver<Result<(), String>>,
    ) -> Result<crate::runtime::child_turn::ChildSegmentTurn> {
        let (source, config) = match &self.source {
            WorkerSegmentSource::Ordinary { sequence, authority } => {
                authority.verify()?;
                let source = sequence.lock().await.record(input).await?;
                (source, Arc::clone(&authority.snapshots().generation.effective))
            }
            WorkerSegmentSource::Operator { sequence, authority } => {
                authority.verify()?;
                let source = sequence
                    .lock()
                    .await
                    .record(input, self.service.execution_approval_ledger())
                    .await?;
                (source, Arc::clone(&authority.snapshots().generation.effective))
            }
        };
        let turn = boxed_worker_segments(|| {
            crate::runtime::child_turn::ChildSegmentTurn::admit(
                Arc::clone(&self.service),
                source,
                self.fabric.clone(),
                config,
                &self.owner,
                cancel,
                Some(Arc::clone(&self.completion.usage)),
            )
        })
        .await?;
        anyhow::ensure!(
            Arc::ptr_eq(&turn.runtime().holder, &self.runtime),
            "worker segment turn opened outside the worker publication"
        );
        Ok(turn.with_child_cleanup(acknowledgement))
    }
}

fn owned_worker_future(
    manifest: WorkerManifest,
    steer_rx: Option<tokio::sync::mpsc::Receiver<String>>,
    mailbox_rx: Option<crate::session_worker::mailbox::WorkerMailboxInbox>,
    explicit_config_dir: Option<&str>,
    transport: Option<AuthenticatedWorkerTransport>,
) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<PreparedWorkerResult>> + Send + '_>> {
    Box::pin(run_owned_manifest(
        manifest,
        steer_rx,
        mailbox_rx,
        explicit_config_dir,
        transport,
    ))
}

pub(crate) fn worker_child_skill_reader(
    config: &Config,
    catalog: &crate::tools::capability::catalog::CapabilityCatalog,
    allowed: &std::collections::BTreeSet<crate::tools::capability::contract::CapabilityRef>,
) -> anyhow::Result<crate::tools::SkillReadTool> {
    let references: Vec<_> = allowed.iter().cloned().collect();
    let metadata: Vec<crate::skills::SkillMetadata> = catalog
        .resolve(&references)?
        .into_iter()
        .filter_map(|entry| entry.skill_metadata.as_deref().cloned())
        .collect();
    Ok(crate::tools::SkillReadTool::new(config.workspace_dir.clone(), config.clone()).with_child_metadata(metadata))
}

async fn run_owned_manifest(
    manifest: WorkerManifest,
    mut steer_rx: Option<tokio::sync::mpsc::Receiver<String>>,
    mut mailbox_rx: Option<crate::session_worker::mailbox::WorkerMailboxInbox>,
    explicit_config_dir: Option<&str>,
    transport: Option<AuthenticatedWorkerTransport>,
) -> Result<PreparedWorkerResult> {
    transport
        .as_ref()
        .context("worker source requires authenticated transport")?
        .verify_manifest(&manifest)
        .map_err(refusal::tag(WorkerRefusalReason::ManifestInvalid))?;
    anyhow::ensure!(
        manifest
            .temperature_override
            .is_none_or(|value| value.is_finite() && value.to_bits() == manifest.temperature.to_bits()),
        "worker caller temperature differs from its sealed temperature"
    );
    if manifest.ordinary_source.is_some() == manifest.operator_source.is_some() {
        return Err(crate::session_worker::protocol::WorkerManifestUnsupported.into());
    }
    // Everything the parent decided (owner, level, place, model, published
    // surface) comes from this sealed call context, not from our configuration.
    let call = Arc::new(crate::session_worker::protocol::require_call_context(&manifest)?.clone());
    let explicit_config_dir = explicit_config_dir
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .context("session-worker requires the parent --config-dir")?;
    if Path::new(explicit_config_dir) != manifest.config_dir {
        return Err(refusal::refusal(
            WorkerRefusalReason::ConfigSourceMismatch,
            "session-worker config source does not match sealed manifest",
        ));
    }

    let generation_before = match config_source_generation(&manifest.config_dir) {
        Ok(generation) => generation,
        Err(error) if manifest.operator_source.is_some() => {
            let authenticated = transport.as_ref().context("operator worker transport missing")?;
            // This witness exists only before config load and any provider/segment work.
            let failure = crate::session_worker::startup_failure::AuthenticatedStartupFailure::attest(
                &authenticated.key,
                authenticated.manifest_digest,
                &manifest.run_id,
                format!("{error:#}"),
            )?;
            return Err(failure.into());
        }
        Err(error) => return Err(error),
    };
    if generation_before != manifest.config_generation {
        return Err(refusal::refusal(
            WorkerRefusalReason::ConfigGenerationMismatch,
            format!(
                "session-worker config generation mismatch before load: expected {}, found {}",
                manifest.config_generation, generation_before
            ),
        ));
    }
    let mut config = Config::load_existing_read_only_with_config_dir(Some(explicit_config_dir)).await?;
    // The worker is a separate process and never reaches `runtime::mode::dispatch`,
    // so it installs the hang-detection thresholds itself. Without this it would
    // silently run on the built-in defaults instead of the operator's config.
    crate::agent::idle::install(config.runtime.idle_hang_secs);
    let generation_after = config_source_generation(&manifest.config_dir)?;
    if generation_after != manifest.config_generation {
        return Err(refusal::refusal(
            WorkerRefusalReason::ConfigGenerationMismatch,
            format!(
                "session-worker config generation changed during load: expected {}, found {}",
                manifest.config_generation, generation_after
            ),
        ));
    }
    // Config loading resolves relative paths from the worker's physical
    // config directory. Restore the authenticated parent's spelling before
    // checking signed parent snapshots, while requiring the same filesystem
    // identity as the loaded configuration.
    let source_workspace = worker_source_workspace(&manifest)?;
    anyhow::ensure!(
        config.workspace_id() == source_workspace,
        "session-worker parent workspace differs from configuration"
    );
    anyhow::ensure!(
        crate::config::generation::process_paths_match(&config.workspace_dir, &call.workspace_root)?,
        "session-worker call context workspace differs from its sealed source"
    );
    if let Some(manifest_workspace_id) = manifest.workspace_id.as_deref() {
        anyhow::ensure!(
            manifest_workspace_id == source_workspace,
            "session-worker manifest workspace identity differs from its sealed source"
        );
    }
    let parent_workspace_id = config.workspace_id().into_owned();
    config.workspace_dir = call.workspace_root.clone();
    // All three sources are covered by the worker transport signature. The
    // effective-config seal below additionally authenticates this override.
    let binding = manifest
        .ordinary_source
        .as_ref()
        .map(|source| &source.config_generation)
        .or_else(|| {
            manifest
                .operator_source
                .as_ref()
                .map(|source| &source.config_generation)
        })
        .context("session-worker signed configuration binding missing")?;
    config.runtime.workdir = binding.working_root.clone();
    // Tool and policy root: the authenticated parent workspace. The worker's
    // private `manifest.workspace_dir` only holds the worker's own state (sealed
    // snapshot, isolated database, identity copy, cleanup target).
    let parent_workspace = call.workspace_root.clone();
    let tool_working_root = call.working_dir.clone();
    anyhow::ensure!(
        binding.working_root.as_deref().unwrap_or(&parent_workspace) == tool_working_root,
        "session-worker call context working directory differs from its sealed configuration binding"
    );
    let working_root_sealed: bool = binding.working_root.is_some();
    tracing::info!(
        tool_root = "parent_workspace",
        working_root_sealed,
        "session worker roots tools at the parent workspace"
    );

    let operator_snapshots = if manifest.operator_source.is_some() {
        Some(super::operator_source::restore(
            &manifest,
            config.clone(),
            transport.as_ref().context("operator worker transport missing")?,
        )?)
    } else {
        None
    };
    let ordinary_snapshots = if manifest.ordinary_source.is_some() {
        Some(super::ordinary_source::restore(
            &manifest,
            config.clone(),
            transport.as_ref().context("ordinary worker transport missing")?,
        )?)
    } else {
        None
    };
    let configured_memory_backend =
        crate::memory::effective_memory_backend_name(&config.memory.backend, Some(&config.storage.provider.config));
    validate_parent_memory_backend(&manifest, &configured_memory_backend)?;
    // Read-only skills retain the authenticated parent's catalog location.
    // The worker's private workspace scopes mutable tools, but rebuilding the
    // reader there would lose the signed skill bindings inherited by the child.
    let source_skill_binding = ordinary_snapshots
        .as_ref()
        .map(|parent| (&parent.catalog, &parent.scope.gate_inputs().0.allowed))
        .or_else(|| {
            operator_snapshots
                .as_ref()
                .map(|parent| (&parent.catalog, parent.publication.allowed()))
        });
    let source_skill_reader = source_skill_binding
        .map(|(catalog, allowed)| -> anyhow::Result<Box<dyn crate::tools::Tool>> {
            Ok(Box::new(super::worker_child_skill_reader(&config, catalog, allowed)?))
        })
        .transpose()?;
    config.workspace_dir = manifest.workspace_dir.clone();
    let level = worker_call_level(
        &config,
        &manifest,
        &call,
        ordinary_snapshots.as_ref(),
        operator_snapshots.as_ref(),
    )?;
    config.autonomy.level = level;
    // FIX-P1-31: honour the configured `security.audit` block on the gate audit path.
    // The worker's calls are decided with its agent's approval preset, read
    // from its own loaded configuration (consulted only below Full).
    let presets = crate::security::tool_approvals::worker_tool_approvals(
        &config,
        manifest.agent_id.as_deref(),
        ordinary_snapshots
            .as_ref()
            .and_then(|parent| parent.parent.memory_scope().agent_partition.as_ref()),
    );
    let security = Arc::new(crate::security::tool_approvals::with_tool_approvals(
        SecurityPolicy {
            autonomy: level,
            ..SecurityPolicy::from_config(&config.autonomy, &parent_workspace)
                .with_workspace_id(parent_workspace_id.clone())
                .with_audit_config(config.security.audit.clone())
        },
        presets,
    ));

    // Config view for workspace-rooted tools. `config.runtime.workdir` itself
    // stays as sealed (the seal check compares it); only this copy changes.
    let tool_config = build_worker_tool_config(&config, &parent_workspace, tool_working_root);

    let provider_runtime_options = crate::providers::provider_runtime_options_from_config(&config);

    #[cfg(feature = "wasm-plugins")]
    let wasm_early_runtime =
        if manifest.provider_name.starts_with("wasm:") || configured_memory_backend.starts_with("wasm:") {
            crate::plugins::init_plugin_runtime(&config, None).await
        } else {
            None
        };

    let memory: Arc<dyn Memory> = if normalized_worker_memory_strategy(&manifest)? == "shared_fabric" {
        let declared_workspace_id = manifest
            .memory_workspace_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .context("shared_fabric session-worker requires parent memory_workspace_id")?;
        anyhow::ensure!(
            declared_workspace_id == parent_workspace_id,
            "shared_fabric session-worker memory_workspace_id differs from parent workspace"
        );
        Arc::from(crate::memory::create_memory_with_storage_and_routes_with_acl(
            &config.memory,
            &config.embedding_routes_with_references(),
            Some(&config.storage.provider.config),
            &parent_workspace,
            crate::memory::EmbeddingRootCredential::from_config(&config),
            &config.identity_bindings,
            &config.user_policies,
        )?)
    } else {
        Arc::new(crate::memory::SqliteMemory::new_with_path_and_acl(
            manifest.memory_db_path.clone(),
            config.memory.acl_enabled,
        )?)
    };
    #[cfg(feature = "wasm-plugins")]
    let wasm_plugin_runtime = if let Some(runtime) = wasm_early_runtime {
        runtime
            .attach_memory(Arc::clone(&memory))
            .await
            .map_err(|error| anyhow::anyhow!("failed to attach WASM memory backend in session-worker: {error}"))?;
        Some(runtime)
    } else {
        crate::plugins::init_plugin_runtime(&config, Some(Arc::clone(&memory))).await
    };
    let memory_workspace_id = manifest
        .memory_workspace_id
        .as_deref()
        .or(manifest.workspace_id.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| manifest.workspace_dir.to_string_lossy().to_string());
    let memory_fabric =
        MemoryFabric::new(memory.clone(), memory_workspace_id).with_event_recording(manifest.memory_event_recording);
    let decision_fabric = ordinary_snapshots
        .as_ref()
        .map(|source| &source.generation)
        .or_else(|| operator_snapshots.as_ref().map(|source| &source.generation))
        .map(|generation| worker_decision_fabric(&manifest, generation, &memory_fabric))
        .transpose()?;
    let (ordinary_authority, ordinary_lifetime) = if let Some(source) = ordinary_snapshots {
        let (authority, lifetime) = source
            .issue(
                &manifest,
                decision_fabric
                    .as_ref()
                    .context("ordinary worker source storage missing")?
                    .clone(),
                &CancellationToken::new(),
            )
            .await?;
        (Some(authority), Some(lifetime))
    } else {
        (None, None)
    };
    let (operator_authority, operator_lifetime) = if let Some(source) = operator_snapshots {
        let (authority, lifetime) = source
            .issue(
                &manifest,
                decision_fabric
                    .as_ref()
                    .context("operator worker source storage missing")?
                    .clone(),
                &CancellationToken::new(),
            )
            .await?;
        (Some(authority), Some(lifetime))
    } else {
        (None, None)
    };
    let worker_event_scope = ordinary_authority.as_ref().map_or_else(
        || worker_message_event_scope(&manifest),
        |authority| authority.logical_scope(),
    );
    let worker_event_scope = operator_authority
        .as_ref()
        .map_or(worker_event_scope, |authority| authority.logical_scope());
    // Logical completion belongs to the authenticated source authority.
    // Worker model segments and worker-result events keep their own scope.
    let logical_task_scope = worker_event_scope.clone();

    // Capture completion-only authority before the driver can be cancelled.
    // Model segment authority remains independently checked per segment.
    let logical_terminal = match (ordinary_authority.as_deref(), operator_authority.as_deref()) {
        (Some(authority), None) => {
            crate::agent::terminal::logical::LogicalTaskTerminalRef::ordinary_process(authority)?
        }
        (None, Some(authority)) => {
            crate::agent::terminal::logical::LogicalTaskTerminalRef::operator_process(authority)?
        }
        _ => anyhow::bail!("worker logical completion requires one authenticated source authority"),
    };

    let (provider, child_source_proof): (Arc<dyn Provider>, _) = if let Some(authority) = &operator_authority {
        (authority.binding().provider(), Some(authority.source_proof()?))
    } else if let Some(authority) = &ordinary_authority {
        (authority.binding().provider(), Some(authority.source_proof()?))
    } else {
        return Err(crate::session_worker::protocol::WorkerManifestUnsupported.into());
    };
    // The worker's own sealed binding resolved its credential from config and
    // the sealed reference; the manifest carries no credential value.
    let worker_binding = operator_authority
        .as_ref()
        .map(|authority| authority.binding())
        .or_else(|| ordinary_authority.as_ref().map(|authority| authority.binding()))
        .context("worker provider binding missing")?;
    let credentials = worker_credentials(&manifest, worker_binding.credential_api_key(), &config);

    let runtime: Arc<dyn runtime::RuntimeAdapter> = Arc::from(runtime::create_runtime(&config.runtime)?);
    let shared_config = crate::config::new_shared(tool_config.clone());
    let hooks = Arc::new(HookManager::new(parent_workspace.clone()).with_config(Arc::clone(&shared_config)));
    #[cfg(feature = "wasm-plugins")]
    if let Some(plugin_runtime) = &wasm_plugin_runtime {
        hooks.set_plugin_runtime(Arc::clone(plugin_runtime)).await;
    }

    let (composio_key, composio_entity_id) = if config.composio.configured() {
        (
            config.composio.api_key.as_deref(),
            Some(config.composio.entity_id.as_str()),
        )
    } else {
        (None, None)
    };

    let extensions = hooks.control_tool_arcs(Arc::clone(&security));
    #[cfg(feature = "wasm-plugins")]
    let extensions = {
        let mut extensions = extensions;
        if let Some(plugin_runtime) = &wasm_plugin_runtime {
            extensions.extend(plugin_runtime.control_tool_arcs(Arc::clone(&security)));
        }
        extensions
    };
    let full_tools_bundle = tools::all_tools_with_runtime_ext_and_extensions(
        Arc::new(tool_config.clone()),
        shared_config.clone(),
        &security,
        runtime,
        memory.clone(),
        composio_key,
        composio_entity_id,
        &config.browser,
        &config.http_request,
        &parent_workspace,
        &config.agents_with_references(),
        credentials.root_api_key,
        &tool_config,
        extensions,
        Some(Arc::clone(&hooks)),
    );
    if let Some(mcp) = &full_tools_bundle.mcp_tool {
        let parent_catalog = ordinary_authority
            .as_ref()
            .map(|authority| authority.snapshots().catalog.as_ref())
            .or_else(|| {
                operator_authority
                    .as_ref()
                    .map(|authority| authority.snapshots().catalog.as_ref())
            });
        if let Some(catalog) = parent_catalog {
            mcp.seed_process_baseline(catalog);
        }
    }
    let mut full_tools = full_tools_bundle.tools;

    if let Some(source_reader) = source_skill_reader {
        let reader = full_tools
            .iter_mut()
            .find(|tool| tool.name() == "skill_read")
            .context("worker registry missing skill_read")?;
        *reader = source_reader;
    }

    // R16-QA-ISO-01: Isolate each spawned worker's default `task_plan` file so
    // background/QA subagents never clobber the parent session's `active_plan.json`
    // when calling `task_plan` without an explicit `plan_id`.
    if let Some(plan_slot) = full_tools.iter_mut().find(|tool| tool.name() == "task_plan") {
        let sanitized: String = manifest
            .run_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .take(36)
            .collect();
        let worker_plan_id = if sanitized.is_empty() {
            "worker".to_owned()
        } else {
            format!("worker-{sanitized}")
        };
        *plan_slot =
            Box::new(crate::tools::TaskPlanTool::new(Arc::clone(&security)).with_default_plan_id(Some(worker_plan_id)));
    }

    // Recreate the same orchestration surfaces that owning entrypoints append
    // after the base factory. Without this block process workers silently lose
    // sessions_spawn and its shared-registry siblings even with wildcard tool
    // inheritance.
    let active_runs: Arc<tokio::sync::RwLock<Vec<crate::tools::sessions_spawn::SubAgentRun>>> =
        Arc::new(tokio::sync::RwLock::new(Vec::new()));
    let session_fabric = decision_fabric.clone().unwrap_or_else(|| {
        MemoryFabric::new(
            Arc::clone(&memory),
            manifest
                .workspace_id
                .clone()
                .or_else(|| manifest.memory_workspace_id.clone())
                .unwrap_or_else(|| manifest.workspace_dir.to_string_lossy().to_string()),
        )
        .with_event_recording(config.memory.event_recording_config())
    });
    let session_memory = session_fabric.memory();
    let workspace_id = session_fabric.workspace_id().to_owned();
    let spawn_tool = worker_spawn_tool(
        &manifest,
        &config,
        &credentials,
        Arc::clone(&security),
        &provider_runtime_options,
        Arc::clone(&active_runs),
    )
    .with_shared_memory(Arc::clone(&memory))
    .with_parent_hooks(Arc::clone(&hooks))
    .with_source_fabric(session_fabric.clone())
    .with_event_recording(config.memory.event_recording_config());
    let spawn_tools_handle = spawn_tool.tools_handle();
    full_tools.push(Box::new(
        crate::tools::SessionsListTool::new(Arc::clone(&active_runs))
            .with_shared_memory(Arc::clone(&session_memory), workspace_id.clone()),
    ));
    let mut send_tool = crate::tools::SessionsSendTool::with_security(Arc::clone(&active_runs), Arc::clone(&security))
        .with_shared_memory(Arc::clone(&session_memory))
        .with_source_fabric(session_fabric.clone())
        .with_event_recording(config.memory.event_recording_config());
    if let Some(address) = &manifest.session_addr {
        send_tool = send_tool.with_mailbox(Arc::new(crate::messaging::worker::WorkerSender {
            address: address.clone(),
        }));
    }
    full_tools.push(Box::new(send_tool));
    full_tools.push(Box::new(
        crate::tools::SubagentsTool::with_security(Arc::clone(&active_runs), Arc::clone(&security))
            .with_shared_memory(Arc::clone(&session_memory))
            .with_source_fabric(session_fabric.clone())
            .with_event_recording(config.memory.event_recording_config()),
    ));
    full_tools.push(Box::new(
        crate::tools::SessionsHistoryTool::new(Arc::clone(&active_runs))
            .with_shared_memory(Arc::clone(&session_memory), workspace_id.clone()),
    ));
    full_tools.push(Box::new(
        crate::tools::SessionStatusTool::new(
            Arc::clone(&active_runs),
            &manifest.provider_name,
            &manifest.model,
            vec!["session-worker".to_string()],
        )
        .with_shared_memory(Arc::clone(&session_memory), workspace_id),
    ));
    full_tools.push(Box::new(spawn_tool));
    full_tools.push(Box::new(crate::tools::DaemonMessageSendTool::from_config(
        &tool_config,
        Arc::clone(&security),
    )));
    full_tools.push(Box::new(
        crate::tools::ImageTool::new(
            Arc::clone(&provider),
            &manifest.model,
            manifest.temperature,
            Arc::clone(&security),
            config.multimodal.clone(),
        )
        .with_provider_name(&manifest.provider_name)
        .with_model_catalog(crate::providers::selection::catalog_for(&config)),
    ));
    full_tools.push(Box::new(crate::tools::ConfigReloadTool::with_security(
        shared_config.clone(),
        Arc::clone(&security),
    )));
    full_tools.push(Box::new(
        crate::tools::GatewayTool::new(
            shared_config,
            &manifest.provider_name,
            &manifest.model,
            vec!["session-worker".to_string()],
        )
        .with_tools_count(full_tools.len() + 1)
        .with_security(Arc::clone(&security))
        .without_restart_signal(),
    ));

    verify_worker_orchestration_tool_names(full_tools.iter().map(|tool| tool.name()))?;

    let tools_registry = select_tools_for_manifest(full_tools, &manifest).await?;
    let _ = spawn_tools_handle.set(&tools_registry);
    let child_service = if let Some(authority) = &ordinary_authority {
        Some(
            crate::runtime::turn_publication::OrdinaryProcessPublication {
                authority: Arc::clone(authority),
                registry: Arc::clone(&tools_registry),
                security: Arc::clone(&security),
                runtime: crate::runtime::turn_publication::PublicationLoopRuntime {
                    hooks: Arc::clone(&hooks),
                    observer: Arc::new(NoopObserver),
                },
                chat_lineage: manifest.direct_tools.is_some(),
                // The surface the parent published for this worker, as sealed.
                surface_policy: call.surface_policy(),
                call: Some(Arc::clone(&call)),
            }
            .publish()
            .await?,
        )
    } else if let Some(authority) = &operator_authority {
        Some(
            crate::runtime::turn_publication::OperatorProcessPublication {
                authority: Arc::clone(authority),
                registry: Arc::clone(&tools_registry),
                security: Arc::clone(&security),
                runtime: crate::runtime::turn_publication::PublicationLoopRuntime {
                    hooks: Arc::clone(&hooks),
                    observer: Arc::new(NoopObserver),
                },
                chat_lineage: manifest.direct_tools.is_some(),
                // The surface the parent published for this worker, as sealed.
                surface_policy: call.surface_policy(),
                call: Some(Arc::clone(&call)),
            }
            .publish()
            .await?,
        )
    } else {
        None
    };
    let native_tools = match (child_service.as_ref(), child_source_proof.as_ref()) {
        (Some(service), Some(proof)) => service.model_uses_native_tool_calls(proof, provider.as_ref()),
        (None, None) => {
            crate::providers::selection::catalog_for(&config)
                .effective_provider_capabilities(
                    &manifest.provider_name,
                    &manifest.model,
                    provider.capabilities_for(
                        &manifest.model,
                        crate::providers::traits::ProviderRequestMode::NonStreaming,
                    ),
                )
                .native_tool_calling
        }
        _ => anyhow::bail!("worker child service and source proof differ"),
    };
    let provider_started_at = chrono::Utc::now();

    let child_segments = if let Some(authority) = &ordinary_authority {
        Some(Arc::new(WorkerChildSegments {
            source: WorkerSegmentSource::Ordinary {
                sequence: tokio::sync::Mutex::new(authority.segments()?),
                authority: Arc::clone(authority),
            },
            service: Arc::clone(child_service.as_ref().context("ordinary worker service missing")?),
            runtime: Arc::clone(
                child_service
                    .as_ref()
                    .context("ordinary worker service missing")?
                    .runtime_holder(),
            ),
            fabric: authority.source_fabric().clone(),
            owner: crate::runtime::turn_cleanup::current_tracker().context("ordinary worker cleanup owner missing")?,
            completion: ChildCompletionPort {
                usage: Arc::new(
                    crate::runtime::turn_terminal::TerminalUsageCollector::new_ordinary(
                        authority.snapshots().parent.workspace_id().to_owned(),
                        authority.snapshots().parent.owner_id().to_owned(),
                        manifest.run_id.clone(),
                        authority
                            .snapshots()
                            .generation
                            .effective
                            .memory
                            .event_recording_config(),
                    )
                    .with_ordinary_journal(
                        crate::runtime::child_source::ordinary_process::journal::OrdinarySegmentJournal::new(
                            authority,
                        )?,
                    ),
                ),
            },
        }))
    } else if let Some(authority) = &operator_authority {
        Some(Arc::new(WorkerChildSegments {
            source: WorkerSegmentSource::Operator {
                sequence: tokio::sync::Mutex::new(authority.segments()?),
                authority: Arc::clone(authority),
            },
            service: Arc::clone(child_service.as_ref().context("operator worker service missing")?),
            runtime: Arc::clone(
                child_service
                    .as_ref()
                    .context("operator worker service missing")?
                    .runtime_holder(),
            ),
            fabric: authority.source_fabric().clone(),
            owner: crate::runtime::turn_cleanup::current_tracker().context("operator worker cleanup owner missing")?,
            completion: ChildCompletionPort {
                usage: Arc::new(
                    crate::runtime::turn_terminal::TerminalUsageCollector::new_ordinary(
                        authority.snapshots().parent.workspace_id().to_owned(),
                        authority.snapshots().parent.owner_id().to_owned(),
                        manifest.run_id.clone(),
                        authority
                            .snapshots()
                            .generation
                            .effective
                            .memory
                            .event_recording_config(),
                    )
                    .with_operator_journal(
                        crate::runtime::child_source::operator_process::journal::OperatorSegmentJournal::new(
                            authority,
                        )?,
                    ),
                ),
            },
        }))
    } else {
        None
    };

    let process_denials = Arc::new(crate::session_worker::denials::DenialSink::default());
    let run_future = boxed_worker_segments(|| async {
        let mut initial_history: Vec<crate::providers::ChatMessage> = manifest
            .seed_history
            .iter()
            .map(|turn| crate::agent::turn_contracts::stored_turn_message(turn.role.clone(), turn.content.clone()))
            .collect();
        if !initial_history.is_empty() {
            initial_history.push(crate::agent::turn_contracts::inbound_user_message(&manifest.task));
        }

        let observer = NoopObserver;
        let scope_ctx = match (
            manifest.scope_sender.as_deref(),
            manifest.scope_channel.as_deref(),
            manifest.scope_chat_type.as_deref(),
            manifest.scope_chat_id.as_deref(),
        ) {
            (Some(sender), Some(channel), Some(chat_type), Some(chat_id))
                if !sender.is_empty() && !channel.is_empty() && !chat_type.is_empty() && !chat_id.is_empty() =>
            {
                Some(ScopeContext {
                    policy: &security,
                    sender,
                    channel,
                    chat_type,
                    chat_id,
                    session_key: Some(manifest.session_scope_key.as_str()),
                    owner_id: manifest.owner_id.as_deref(),
                    owner_isolated: manifest.owner_isolated,
                    topic_id: manifest.topic_id.as_deref(),
                    task_id: manifest.parent_task_id.as_deref(),
                    source_message_event_id: manifest.source_message_event_id.as_deref(),
                    config_generation_id: manifest.runtime_config_generation_id,
                    config_source_revision: manifest.runtime_config_source_revision.as_deref(),
                })
            }
            _ => None,
        };
        // Borrow everything the segment needs once, outside the closure: an
        // `async move` segment future must capture `Copy` references, never move
        // fields out of the `FnMut` closure's captured environment.
        let provider_ref = provider.as_ref();
        let observer_ref = &observer;
        let hooks_ref = hooks.as_ref();
        let scope_ctx_ref = scope_ctx.as_ref();
        let memory_ref = &memory;
        let provider_name_ref: &str = &manifest.provider_name;
        let model_ref: &str = &manifest.model;
        // The tool-execution ledger is worker state, not a tool root.
        let workspace_dir_ref: &Path = &manifest.workspace_dir;
        let compaction_config_ref = manifest.compaction_config.as_ref();
        let multimodal_ref = &config.multimodal;
        let low_priority_tools_ref: &[String] = &config.agent.low_priority_tools;
        let temperature = manifest.temperature;
        let temperature_override = manifest.temperature_override;
        let read_only_window = config.agent.read_only_tool_concurrency_window;
        let priority_scheduling_enabled = config.agent.priority_scheduling_enabled;
        let tools_registry_ref = &tools_registry;
        let memory_fabric_ref = &memory_fabric;
        let child_segments_ref = &child_segments;
        let security_ref = security.as_ref();
        let raw_task = manifest.task.as_str();
        let manifest_ref = &manifest;
        let prompt_config_ref = &tool_config;
        // The relay needs all three: the parent sealed it, the pipe is
        // authenticated, and the stdin reader that carries decisions is running.
        let approval_relay =
            manifest.approval_relay && crate::session_worker::stdout::is_authenticated() && steer_rx.is_some();
        // K-C3: the first input of a child segment is opened through `open_turn`
        // with the seed, once; the first segment call carries no steer.
        let mut first_open = Some(manifest.seed_history.clone());
        let (history, loop_result) = run_segments_with_controls(
            initial_history,
            &mut steer_rx,
            &mut mailbox_rx,
            |mut segment_history, cancel, raw_steer| {
                let process_denials = Arc::clone(&process_denials);
                let tools_registry = Arc::clone(tools_registry_ref);
                let memory = Arc::clone(memory_ref);
                let child_segments = child_segments_ref.clone();
                let request_event_fabric = child_segments
                    .as_ref()
                    .map_or_else(|| memory_fabric_ref.clone(), |segments| segments.fabric.clone());
                let open_seed = if raw_steer.is_none() { first_open.take() } else { None };
                async move {
                    let parent = crate::runtime::turn_cleanup::current_tracker();
                    let mut cleanup = match crate::runtime::turn_cleanup::CleanupScope::new(
                        parent.as_ref(),
                        CancellationToken::new(),
                    ) {
                        Ok(cleanup) => cleanup,
                        Err(error) => {
                            return (
                                segment_history,
                                Err(error.context(crate::runtime::turn_cleanup::CleanupIncomplete)),
                            );
                        }
                    };
                    let child_turn = if let Some(segments) = child_segments.as_ref() {
                        let (sender, receiver) = tokio::sync::oneshot::channel();
                        cleanup = cleanup.with_acknowledgement(Some(sender));
                        let steering_input = raw_steer.as_deref().map(steering_instruction);
                        match boxed_worker_segments(|| {
                            segments.admit(steering_input.as_deref().unwrap_or(raw_task), &cancel, receiver)
                        })
                        .await
                        {
                            Ok(turn) => Some(turn),
                            Err(error) => return (segment_history, Err(error)),
                        }
                    } else {
                        None
                    };

                    let initial_input = segment_history.is_empty();
                    let selected_prompt = if let Some(turn) = child_turn.as_ref() {
                        match turn.prompt_skills() {
                            Ok(skills) => Some(build_worker_system_prompt_with_skills(
                                manifest_ref,
                                prompt_config_ref,
                                native_tools,
                                &skills,
                            )),
                            Err(error) => return (segment_history, Err(error)),
                        }
                    } else if segment_history.first().is_none_or(|message| message.role != "system") {
                        Some(build_worker_system_prompt(
                            manifest_ref,
                            prompt_config_ref,
                            native_tools,
                        ))
                    } else {
                        None
                    };
                    let open_first = match (child_turn.as_ref(), child_segments.as_ref(), open_seed) {
                        (Some(turn), Some(segments), Some(seed)) => Some((turn, segments, seed)),
                        _ => None,
                    };
                    if let Some((turn, segments, seed)) = open_first {
                        let opened = match selected_prompt {
                            Some(prompt) => turn.open_first_input(seed, prompt, Some(hooks_ref)).await,
                            None => Err(anyhow::anyhow!("worker opening prompt missing")),
                        };
                        match opened {
                            Ok(opened_history) => segment_history = opened_history,
                            Err(error) => {
                                let result = cleanup.run(async { Err::<(), _>(error) }).await;
                                let error = result.err().unwrap_or_else(|| anyhow::anyhow!("worker opening failed"));
                                if let Err(settlement) =
                                    segments.completion.fail(turn, &error, cancel.is_cancelled()).await
                                {
                                    return (segment_history, Err(settlement));
                                }
                                return (segment_history, Err(error));
                            }
                        }
                    } else {
                        if let Some(prompt) = selected_prompt {
                            if let Some(system) = segment_history.first_mut().filter(|message| message.role == "system")
                            {
                                *system = ChatMessage::system(prompt);
                            } else {
                                segment_history.insert(0, ChatMessage::system(prompt));
                            }
                        }
                        if initial_input {
                            segment_history.push(crate::agent::turn_contracts::inbound_user_message(raw_task));
                        }
                        if let (Some(turn), Some(segments)) = (child_turn.as_ref(), child_segments.as_ref()) {
                            if let Err(error) = turn.enrich_input(&mut segment_history).await {
                                let result = cleanup.run(async { Err::<(), _>(error) }).await;
                                let error = result
                                    .err()
                                    .unwrap_or_else(|| anyhow::anyhow!("worker enrichment failed"));
                                if let Err(settlement) =
                                    segments.completion.fail(turn, &error, cancel.is_cancelled()).await
                                {
                                    return (segment_history, Err(settlement));
                                }
                                return (segment_history, Err(error));
                            }
                        }
                    }
                    let Some(admitted_turn) = child_turn.as_ref() else {
                        return (
                            segment_history,
                            Err(anyhow::anyhow!("worker decision admission missing")),
                        );
                    };
                    // R9/R26: an enabled engine analyses the worker turn on its
                    // own runtime context and accounting scope; a disabled engine
                    // returns no advice without constructing anything.
                    let routing = admitted_turn.routing();
                    let advice = routing.service.advisory().analyze_turn(routing.runtime, &cancel).await;
                    let adapter = child_turn.as_ref().map(|turn| {
                        // With the relay, an `Ask` goes to the parent's approval
                        // surface; the worker keeps no ledger and never issues a
                        // grant. Without it, approval stays denied (`no_resolver`).
                        let mut adapter = if approval_relay {
                            turn.adapter_with_approval(Arc::new(
                                crate::session_worker::approval::client::WorkerApprovalClient,
                            ))
                        } else {
                            turn.adapter()
                        };
                        adapter.live_frames =
                            Some(Arc::clone(&process_denials) as Arc<dyn crate::agent::live_frames::LiveFrameSink>);
                        adapter.tool_execution_context.approval_ledger = None;
                        adapter.tool_execution_context.pending_approval_denied = !approval_relay;
                        adapter
                    });
                    let child_execution = adapter.as_ref().map(|adapter| adapter.tool_execution_context.clone());
                    let child_scope = child_execution.as_ref().map(|context| {
                        let envelope = &context.envelope;
                        ScopeContext::from_execution_context(
                            security_ref,
                            context,
                            envelope.recipient.as_deref().unwrap_or_default(),
                        )
                    });
                    let loop_scope = child_scope.as_ref().or(scope_ctx_ref);
                    let loop_result = cleanup
                        .run(crate::providers::model_settings::with_temperature(
                            temperature_override,
                            Box::pin(run_turn(
                                &mut segment_history,
                                crate::agent::turn_request::TurnRequest {
                                    advice,
                                    channel_name: "session-worker",
                                    scope: loop_scope,
                                    mode: crate::agent::turn_contracts::ChatMode::default(),
                                    silent: true,
                                    expose_stay_silent: false,
                                    multimodal: multimodal_ref,
                                    schedule: crate::agent::turn_request::TurnSchedule {
                                        read_only_tool_concurrency_window: read_only_window,
                                        priority_scheduling_enabled,
                                        low_priority_tool_names: low_priority_tools_ref.to_vec(),
                                    },
                                    compaction: child_turn
                                        .as_ref()
                                        .map(|turn| turn.compaction())
                                        .or(compaction_config_ref),
                                    // The parent already selected and sealed this worker's
                                    // capability set. Reapplying language-dependent intent
                                    // tiering here would silently hide inherited tools and
                                    // make process mode weaker than task mode.
                                    decision: admitted_turn.routing(),
                                },
                                crate::agent::turn_request::TurnServices {
                                    provider: provider_ref,
                                    provider_name: provider_name_ref,
                                    model: model_ref,
                                    temperature,
                                    tools_registry,
                                    observer: observer_ref,
                                    hooks: hooks_ref,
                                    approval: None,
                                    approval_resolver: None,
                                    runtime_adapter: adapter,
                                    // The ledger comes from `memory` directly: a session worker without a
                                    // resolved ingest scope must still be able to run side-effecting tools.
                                    memory: crate::agent::turn_request::ToolLoopMemory::new(
                                        &memory,
                                        workspace_dir_ref,
                                        loop_scope.map(|ctx| {
                                            DocumentIngestRuntime::from_scope(Arc::clone(&memory), ctx)
                                                .with_child_partition(
                                                    child_execution
                                                        .as_ref()
                                                        .and_then(|context| context.envelope.agent_partition.as_ref()),
                                                )
                                                .into_nested_turn()
                                        }),
                                    )
                                    .with_event_fabric(request_event_fabric)
                                    .with_rendered_stored_handoffs()
                                    // Every segment this worker runs for its session
                                    // (steers, mailbox deliveries) keeps one usage anchor.
                                    .with_tool_surface_reserve(
                                        crate::context::budget::session_reserves::session_tool_surface_reserve(
                                            &manifest_ref.session_scope_key,
                                        ),
                                    ),
                                },
                                crate::agent::turn_request::TurnDelivery {
                                    // Steering cancels the in-flight segment; without a token the
                                    // worker could only append after the loop finished on its own.
                                    cancellation: Some(cancel.clone()),
                                    on_delta: None,
                                    on_tool_call: None,
                                },
                            )),
                        ))
                        .await;
                    if let (Some(turn), Some(segments)) = (child_turn.as_ref(), child_segments.as_ref()) {
                        let settlement = match &loop_result {
                            Ok((outcome, trace)) => segments.completion.complete(turn, outcome, trace).await,
                            Err(error) => {
                                segments
                                    .completion
                                    .fail(turn, error, loop_cancelled(error, &cancel))
                                    .await
                            }
                        };
                        if let Err(error) = settlement {
                            return (segment_history, Err(error));
                        }
                    }
                    let loop_result = loop_result.map(|(outcome, trace)| (outcome.into_text(), trace));
                    (segment_history, loop_result)
                }
            },
        )
        .await;
        (loop_result, history.len())
    });

    let run_future = with_manifest_spawn_context(
        &manifest,
        child_segments
            .as_ref()
            .map(|segments| Arc::clone(&segments.completion.usage)),
        run_future,
    );

    let result = run_future.await;
    // The worker process exits once its result is reported: deliver the queued
    // TurnComplete/Error hook events first.
    hooks.drain_for_shutdown().await;

    let (loop_result, history_commit_len) = result;
    let (mut worker_result, terminal_status) = match loop_result {
        Ok((output, trace)) => {
            let tokens_used = trace.tokens_used;
            (
                WorkerResult {
                    denials: Vec::new(),
                    ordinary_completion: None,
                    operator_completion: None,
                    success: true,
                    output: if output.trim().is_empty() {
                        "[Sub-agent produced no output]".to_string()
                    } else {
                        output
                    },
                    error: None,
                    tokens_used: tokens_used.has_any_tokens().then_some(tokens_used),
                    cancelled: false,
                },
                crate::agent::terminal::TurnTerminalStatus::Completed,
            )
        }
        Err(error) => {
            let cancelled = crate::agent::turn_contracts::is_tool_loop_cancelled(&error);
            (
                WorkerResult {
                    denials: Vec::new(),
                    ordinary_completion: None,
                    operator_completion: None,
                    success: false,
                    output: String::new(),
                    error: Some(format!(
                        "worker execution in {} (memory {}): {error:#}",
                        manifest.workspace_dir.display(),
                        manifest.memory_db_path.display()
                    )),
                    tokens_used: None,
                    cancelled,
                },
                if cancelled {
                    crate::agent::terminal::TurnTerminalStatus::Cancelled
                } else {
                    crate::agent::terminal::TurnTerminalStatus::Failed
                },
            )
        }
    };

    worker_result.denials = process_denials.take()?;
    if let Some(segments) = child_segments.as_ref() {
        let recorded = segments.recorded_count().await;
        let confirmed = u64::try_from(segments.completion.usage.confirmed_count())?;
        anyhow::ensure!(
            !worker_result.success || (recorded > 0 && recorded == confirmed),
            "worker cannot commit completion with unconfirmed segments"
        );
    }

    // Shared child segments already own provider settlement. The logical
    // worker terminal records only completion and delivery, in the same
    // logical source store as its admitted input and segment terminals.
    let terminal_fabric = decision_fabric.as_ref().unwrap_or(&memory_fabric);
    let terminal_receipt = logical_terminal
        .finalize(
            terminal_fabric,
            crate::agent::terminal::TurnTerminalDraft {
                binding: None,
                terminal_id: manifest.run_id.clone(),
                scope: logical_task_scope.clone(),
                status: terminal_status,
                history: worker_result
                    .success
                    .then(|| crate::agent::terminal::TurnHistoryProjection {
                        assistant_content: worker_result.output.clone(),
                        history_commit_len,
                    }),
                history_scope: None,
                provider_outcome: None,
                telemetry: crate::agent::terminal::TurnTerminalTelemetry {
                    summary: if worker_result.success {
                        "session worker completed".to_string()
                    } else {
                        worker_result
                            .error
                            .clone()
                            .unwrap_or_else(|| "session worker failed".to_string())
                    },
                    started_at: provider_started_at,
                    finished_at: chrono::Utc::now(),
                },
                delivery_intent: crate::agent::terminal::TurnDeliveryIntent::Deferred {
                    route: "session_worker_callback".to_string(),
                },
            },
        )
        .await
        .with_context(|| {
            format!(
                "commit session-worker terminal before publishing result in {}",
                terminal_fabric.workspace_id()
            )
        })?;
    if child_segments.is_some() {
        let event = &terminal_receipt.terminal_event;
        let expected_key = format!("turn:{}:final", manifest.run_id);
        anyhow::ensure!(
            (if manifest.memory_event_recording.enabled {
                event.id > 0
            } else {
                event.id == 0
            }) && terminal_receipt.terminal_id == manifest.run_id
                && terminal_receipt.usage_settlement.is_none()
                && event.workspace_id == terminal_fabric.workspace_id()
                && event.owner_id == logical_task_scope.owner_id
                && event.run_id == logical_task_scope.run_id
                && event.session_key == logical_task_scope.session_key
                && event.source == logical_task_scope.source
                && event.event_type == "turn.finalized"
                && event.idempotency_key.as_deref() == Some(expected_key.as_str()),
            "worker logical terminal differs from admitted scope"
        );
        let owner = logical_task_scope
            .owner_id
            .as_deref()
            .context("worker terminal owner missing")?;
        if event.id > 0 {
            let stored = terminal_fabric
                .memory()
                .find_owned_message_event(terminal_fabric.workspace_id(), owner, &event.event_id)
                .await?
                .context("worker logical terminal is not durable")?;
            anyhow::ensure!(
                serde_json::to_value(&stored)? == serde_json::to_value(event)?,
                "worker logical terminal differs from durable record"
            );
        }
    }

    if let (Some(segments), Some(authority)) = (child_segments.as_ref(), ordinary_authority.as_ref()) {
        use sha2::Digest;
        authority.verify()?;
        let terminal = if manifest.memory_event_recording.enabled {
            Some(crate::session_worker::protocol::WorkerSegmentTerminal {
                terminal_id: manifest.run_id.clone(),
                event_id: terminal_receipt.terminal_event.event_id.clone(),
                event_digest: format!(
                    "{:x}",
                    sha2::Sha256::digest(serde_json::to_vec(&terminal_receipt.terminal_event)?)
                ),
            })
        } else {
            None
        };
        let mut evidence = crate::session_worker::protocol::OrdinaryWorkerCompletionEvidence {
            run_id: manifest.run_id.clone(),
            process_id: authority.id().to_string(),
            input_event_id: authority.input().map(|receipt| receipt.event().event_id.clone()),
            recording_enabled: manifest.memory_event_recording.enabled,
            terminal,
            recorded_segments: segments.recorded_count().await,
            confirmed_segments: segments.completion.usage.confirmed_terminal_ids(),
            segments: segments.completion.usage.terminal_references(),
            usage: segments.completion.usage.snapshot(),
            seal: [0; 32],
        };
        evidence.validate_inventory(worker_result.success)?;
        let (child, constraints) = authority.snapshots().scope.gate_inputs();
        evidence.seal = constraints.key.hmac(
            crate::security::runtime_key::KeyDomain::StateFingerprint,
            &[
                b"ordinary-worker-completion-v1",
                child.parent_authority_id.to_string().as_bytes(),
                &evidence.signing_bytes(&worker_result)?,
            ],
        );
        authority.verify()?;
        worker_result.ordinary_completion = Some(evidence);
    }

    if let (Some(segments), Some(authority)) = (child_segments.as_ref(), operator_authority.as_ref()) {
        authority.seal_completion(
            &mut worker_result,
            &terminal_receipt,
            segments.recorded_count().await,
            &segments.completion.usage,
        )?;
    }

    // The result event and the hybrid memory draft persist the worker's reply
    // or error text: redacted like the terminal commit (D-053).
    let event_content = crate::agent::terminal::redact_persisted_text(if worker_result.output.trim().is_empty() {
        worker_result
            .error
            .as_deref()
            .unwrap_or("[session-worker produced no output]")
    } else {
        worker_result.output.as_str()
    });
    SideEffectGate::new(security.as_ref())
        .authorize_resource_operation(
            "session_worker",
            &format!("session_worker:result_event:{}", manifest.run_id),
            ResourceRiskLevel::Low,
            None,
        )
        .map_err(anyhow::Error::msg)?;
    // Sealed over exactly what is stored: this content and the redacted payload.
    let stored_content = crate::agent::terminal::redact_persisted_text(&event_content);
    let mut result_payload = crate::agent::terminal::redact_persisted_json(serde_json::json!({
        "success": worker_result.success,
        "error": worker_result.error,
        "cancelled": worker_result.cancelled,
        "owner_id": manifest.owner_id.as_deref(),
        "topic_id": manifest.topic_id.as_deref(),
        "parent_task_id": manifest.parent_task_id.as_deref(),
        "source_message_event_id": manifest.source_message_event_id.as_deref()
    }));
    crate::runtime::workflow_lineage::insert_payload_keys(&mut result_payload, &worker_event_scope);
    let result_seal_key = ordinary_authority
        .as_ref()
        .map(|authority| authority.snapshots().scope.gate_inputs().1.key.as_ref())
        .or_else(|| {
            operator_authority
                .as_ref()
                .map(|authority| authority.snapshots().key.as_ref())
        });
    if let (Some(key), Some(owner)) = (result_seal_key, worker_event_scope.owner_id.as_deref()) {
        if let Err(error) = crate::session_worker::protocol::seal_worker_result_payload(
            key,
            owner,
            &manifest.run_id,
            &stored_content,
            &mut result_payload,
        ) {
            tracing::warn!(run_id = %crate::agent::diagnostics::text_class(&manifest.run_id), error = %crate::agent::diagnostics::error_class(&error), "session-worker result row stays unsealed");
        }
    }
    let worker_result_event = match memory_fabric
        .record_worker_result_idempotent(
            worker_event_scope.clone(),
            stored_content,
            Some(result_payload.to_string()),
            crate::session_worker::protocol::worker_result_key(&manifest.run_id),
        )
        .await
    {
        Ok(event) => Some(event),
        Err(error) => {
            tracing::warn!(run_id = %crate::agent::diagnostics::text_class(&manifest.run_id), error = %crate::agent::diagnostics::error_class(&error), "failed to record session-worker result event");
            None
        }
    };

    record_hybrid_worker_draft_if_needed(
        &manifest,
        &config,
        &memory_fabric,
        &worker_event_scope,
        &worker_result,
        worker_result_event.as_ref(),
        &event_content,
        security.as_ref(),
    )
    .await;

    Ok(PreparedWorkerResult {
        _ordinary_lifetime: ordinary_lifetime,
        _operator_lifetime: operator_lifetime,
        operator_completion: operator_authority,
        result: worker_result,
        ordinary_completion: ordinary_authority,
    })
}

pub(in crate::session_worker::runner) fn build_worker_tool_config(
    base_config: &Config,
    parent_workspace: &Path,
    tool_working_root: std::path::PathBuf,
) -> Config {
    let mut tool_config = base_config.clone();
    tool_config.workspace_dir = parent_workspace.to_path_buf();
    tool_config.runtime.workdir = Some(tool_working_root);
    tool_config
}
