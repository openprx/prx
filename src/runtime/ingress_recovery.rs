//! Recovery consumes authenticated durable reception, never execution authority.
use crate::memory::ingress_recovery::PendingFacts;
use crate::memory::ingress_recovery::{
    IngressAppendOutcome, IngressAttestation, IngressCapsule, IngressEventLookup, IngressLifetime, IngressLockMissing,
    IngressRecoveryClaim, IngressRecoveryCommit, IngressRecoveryScan, IngressRecoveryScope, IngressRecoveryState,
    MAX_CAPSULE_BYTES, MAX_RECOVERY_EVENT_BYTES, MAX_RECOVERY_PAGE, OrphanCause, input_within_bounds, remaining,
    serialized_within,
};
use crate::memory::recovery_authority::{RecoveryChain, RecoveryMacDomain, RecoveryRepository, RecoveryTag};
use crate::memory::{Memory, MemoryVisibility, MessageEvent, MessageEventInput};
use anyhow::Context;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Marker that repository activation succeeded for this scope. The live
/// handle is [`Memory::recovery_repository`] (`&dyn`), which cannot be stored
/// as `Arc<dyn RecoveryRepository>` without changing the Memory trait. Success
/// is re-verified on every [`RecoveryScope::ingress_recovery_enabled`] call.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ActivatedRepository;

/// Recovery authentication: the activated repository, if any.
#[derive(Clone)]
pub(crate) struct RecoveryAuthority {
    pub(crate) repository: Option<ActivatedRepository>,
}

/// Pinned recovery authority. Reception and interruption recovery do not
/// require a decision service.
#[derive(Clone)]
pub(crate) struct RecoveryScope {
    pub(super) memory: Arc<dyn Memory>,
    pub(super) workspace: std::path::PathBuf,
    pub(super) workspace_id: String,
    pub(super) recordable: bool,
    pub(super) surface: crate::tools::capability::turn_state::TurnSurfaceKind,
    pub(super) authority: Arc<RecoveryAuthority>,
}

impl RecoveryScope {
    pub(super) fn unrecorded(
        memory: Arc<dyn Memory>,
        workspace: std::path::PathBuf,
        surface: crate::tools::capability::turn_state::TurnSurfaceKind,
    ) -> Self {
        let workspace_id = workspace.to_string_lossy().into_owned();
        Self {
            memory,
            workspace,
            workspace_id,
            recordable: false,
            surface,
            authority: Arc::new(RecoveryAuthority { repository: None }),
        }
    }

    /// Initialize durable recovery from pinned runtime inputs, without building
    /// a decision engine, catalog, or execution service. Recording needs both
    /// event recording and an activated recovery repository; without a
    /// repository nothing is recorded or recovered.
    pub(crate) async fn prepare(
        generation: &crate::config::ConfigGeneration,
        memory: Arc<dyn Memory>,
        surface: crate::tools::capability::turn_state::TurnSurfaceKind,
        owner: &Arc<super::turn_cleanup::CleanupTracker>,
    ) -> anyhow::Result<Arc<Self>> {
        let config = &generation.effective;
        let recording = config.memory.event_recording_config();
        let recording_on = recording.enabled && recording.record_user_messages;
        let prepared_memory = Arc::clone(&memory);
        let repository_ready = owned_store_operation(owner, move || {
            prepared_memory.recovery_repository().map_or(Ok(false), |repository| {
                match repository.activate_recovery_authority() {
                    Ok(_) => Ok(true),
                    Err(error) if crate::memory::recovery_authority::is_key_unavailable(&error) => Ok(false),
                    Err(error) => Err(error),
                }
            })
        })
        .await?;
        let recordable = recording_on && repository_ready;
        let scope = Arc::new(Self {
            memory,
            workspace: config.workspace_dir.clone(),
            workspace_id: config.workspace_id().into_owned(),
            recordable,
            surface,
            authority: Arc::new(RecoveryAuthority {
                repository: repository_ready.then_some(ActivatedRepository),
            }),
        });
        owner.retain_recovery(Arc::clone(&scope))?;
        recovery_ready(Arc::clone(&scope)).await?;
        Ok(scope)
    }

    pub(crate) fn ingress_recovery_enabled(&self) -> bool {
        if !self.recordable {
            return false;
        }
        self.memory
            .recovery_repository()
            .is_none_or(|repository| repository.activate_recovery_authority().is_ok())
    }

    pub(crate) fn accepts_ingress_recovery(
        &self,
        memory: &Arc<dyn Memory>,
        workspace: &str,
        surface: crate::tools::capability::turn_state::TurnSurfaceKind,
    ) -> bool {
        Arc::ptr_eq(memory, &self.memory)
            && self.workspace_id == workspace
            && self.surface == surface
            && self.ingress_recovery_enabled()
    }

    /// Reads only the pinned memory/workspace and authenticates the owner.
    /// It grants no execution authority.
    pub(crate) async fn rejoin_terminal(&self, terminal_id: &str, owner_id: &str) -> anyhow::Result<()> {
        self.rejoin_terminal_inner(terminal_id, owner_id, None).await
    }

    pub(crate) async fn rejoin_ingress_terminal(
        &self,
        capsule: &IngressCapsule,
        deadline: Instant,
        owner: &Arc<super::turn_cleanup::CleanupTracker>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            capsule.scope.workspace_id == self.workspace_id,
            "recovery service workspace differs from capsule"
        );
        self.rejoin_terminal_inner(
            &capsule.run_id,
            &capsule.scope.owner_id,
            Some((&capsule.scope, deadline, owner)),
        )
        .await
    }
}

#[derive(Debug, thiserror::Error)]
#[error("input already accepted; execution was not repeated and its outcome remains unconfirmed")]
pub(crate) struct AlreadyAccepted;

/// A retry reused a stable input key with different content. Nothing executes.
#[derive(Debug, thiserror::Error)]
#[error("ingress stable key conflicts with a different input")]
pub(crate) struct IngressConflict;

/// Store/run metadata for diagnostics only; recovery classification is unchanged.
#[derive(Debug)]
pub(crate) struct IngressRecoveryDiagnostic {
    pub(crate) run_id: String,
    pub(crate) memory_store: std::path::PathBuf,
}

impl std::fmt::Display for IngressRecoveryDiagnostic {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "ingress recovery run={} memory_store={}",
            self.run_id,
            self.memory_store.display()
        )
    }
}

impl std::error::Error for IngressRecoveryDiagnostic {}

pub(crate) struct IngressRecorder {
    memory: Arc<dyn Memory>,
    lifetime: Arc<dyn IngressLifetime>,
    deadline: Instant,
    owner: Arc<super::turn_cleanup::CleanupTracker>,
    duplicate: std::sync::atomic::AtomicBool,
    workspace: std::path::PathBuf,
    run_id: std::sync::OnceLock<String>,
    warned_markers: parking_lot::Mutex<std::collections::HashSet<String>>,
    barrier: Arc<tokio::sync::Mutex<()>>,
    source: std::sync::OnceLock<(
        IngressRecoveryScope,
        crate::tools::capability::turn_state::TurnSurfaceKind,
    )>,
}

impl IngressRecorder {
    pub(crate) async fn prepare(
        memory: Arc<dyn Memory>,
        config: &crate::config::Config,
        ticket: &super::turn_cleanup::CleanupTicket,
    ) -> anyhow::Result<Option<Arc<Self>>> {
        let recording = config.memory.event_recording_config();
        if !recording.enabled || !recording.record_user_messages {
            return Ok(None);
        }
        // Repository-only recovery: without a repository nothing is recorded.
        if memory.recovery_repository().is_none() {
            return Ok(None);
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        let prepared_memory = Arc::clone(&memory);
        let activation = owned_store_operation(&ticket.owner(), move || {
            remaining(deadline)?;
            let ready = if let Some(repository) = prepared_memory.recovery_repository() {
                match repository.activate_recovery_authority() {
                    Ok(_) => true,
                    Err(error) if crate::memory::recovery_authority::is_key_unavailable(&error) => {
                        // Unusable key: recovery stays off and startup continues.
                        // Map to Ok so this owner is not marked failed.
                        false
                    }
                    Err(error) => return Err(error),
                }
            } else {
                false
            };
            remaining(deadline)?;
            Ok(ready)
        })
        .await?;
        if !activation {
            return Ok(None);
        }
        let workspace = config.workspace_id().into_owned();
        let lifetime = memory
            .acquire_ingress_lifetime(&workspace, &uuid::Uuid::new_v4().to_string(), deadline)
            .await?;
        ticket.retain_ingress_lifetime(format!("{}:{workspace}", lifetime.namespace()), lifetime.clone())?;
        lifetime.validate(deadline).await?;
        let barrier = recovery_gate(&lifetime)?;
        Ok(Some(Arc::new(Self {
            memory,
            lifetime,
            deadline,
            owner: ticket.owner(),
            duplicate: Default::default(),
            workspace: config.workspace_dir.clone(),
            run_id: Default::default(),
            warned_markers: Default::default(),
            barrier,
            source: Default::default(),
        })))
    }
    pub(crate) fn verify_receipt(&self, event: &MessageEvent) -> anyhow::Result<()> {
        let capsule = capsule_from_event(event)?;
        self.verify(&capsule, event).map(|_| ())
    }
    pub(crate) fn duplicate(&self) -> bool {
        self.duplicate.load(std::sync::atomic::Ordering::Acquire)
    }
    fn input_digest(&self, input: &MessageEventInput) -> anyhow::Result<(String, String)> {
        let repository = self
            .memory
            .recovery_repository()
            .context("recovery repository unavailable")?;
        input_within_bounds(input, MAX_RECOVERY_EVENT_BYTES - MAX_CAPSULE_BYTES)?;
        let tag = repository.recovery_mac(None, RecoveryMacDomain::InputDigestV3, &serde_json::to_vec(input)?)?;
        Ok((tag.key_id, hex::encode(tag.tag)))
    }

    fn sign(&self, capsule: &IngressCapsule) -> anyhow::Result<String> {
        serialized_within(capsule, MAX_CAPSULE_BYTES - 64)?;
        let mut unsigned = capsule.clone();
        unsigned.authentication.clear();
        Ok(hex::encode(self.slot_mac(
            capsule,
            RecoveryMacDomain::CapsuleV3,
            &serde_json::to_vec(&unsigned)?,
        )?))
    }
    fn verify(&self, capsule: &IngressCapsule, input: &MessageEvent) -> anyhow::Result<MessageEventInput> {
        capsule.validate_bounds()?;
        anyhow::ensure!(
            capsule.backend_namespace == self.lifetime.namespace(),
            "ingress capsule belongs to another backend"
        );
        let mut unsigned = capsule.clone();
        unsigned.authentication.clear();
        let tag = hex::decode(&capsule.authentication)?;
        anyhow::ensure!(
            self.verify_slot(
                capsule,
                RecoveryMacDomain::CapsuleV3,
                &serde_json::to_vec(&unsigned)?,
                &tag
            )?,
            "invalid ingress capsule authentication"
        );
        let normalized = original_input(input, capsule)?;
        let digest_matches = self.verify_slot(
            capsule,
            RecoveryMacDomain::InputDigestV3,
            &serde_json::to_vec(&normalized)?,
            &hex::decode(&capsule.input_digest)?,
        )?;
        anyhow::ensure!(digest_matches, "ingress input digest differs from its capsule");
        Ok(normalized)
    }

    /// MAC/verify on the owned blocking worker. A completed `RecoveryKeyUnavailable`
    /// is evidence failure (startup and chat continue), not an unconfirmed write.
    async fn owned_work<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(Arc<Self>) -> anyhow::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let recorder = Arc::clone(self);
        owned_store_read(&self.owner, move || work(recorder)).await
    }

    pub(crate) async fn append(self: &Arc<Self>, input: MessageEventInput) -> anyhow::Result<MessageEvent> {
        Box::pin(self.append_with(input, None)).await
    }

    /// [`Self::append`] that writes the rf attempt row in the input's
    /// transaction (AC-1b2a).
    pub(crate) async fn append_admitting(
        self: &Arc<Self>,
        input: MessageEventInput,
        admission: crate::memory::RfAdmission,
    ) -> anyhow::Result<MessageEvent> {
        Box::pin(self.append_with(input, Some(admission))).await
    }

    async fn append_with(
        self: &Arc<Self>,
        mut input: MessageEventInput,
        admission: Option<crate::memory::RfAdmission>,
    ) -> anyhow::Result<MessageEvent> {
        let _ = self
            .run_id
            .set(input.run_id.clone().context("durable ingress requires run identity")?);
        remaining(self.deadline)?;
        input_within_bounds(&input, MAX_RECOVERY_EVENT_BYTES - MAX_CAPSULE_BYTES)?;
        // The keyed v3 preimage of the stable transport tuple, serialized once.
        let attempted_transport =
            crate::memory::ingress_recovery::transport_preimage(&input, input.raw_payload_json.as_deref());
        let scope = IngressRecoveryScope {
            workspace_id: input.workspace_id.clone(),
            owner_id: input.owner_id.clone().context("durable ingress owner missing")?,
            source: input.source.clone(),
        };
        let surface =
            super::turn_source::ingress_event_surface(&input.source, input.channel.as_deref(), &input.visibility)
                .context("unsupported durable ingress surface")?;
        self.source
            .set((scope.clone(), surface))
            .map_err(|_| anyhow::anyhow!("ingress recorder already owns an input"))?;
        register_recorder(self)?;
        self.boxed_recover(&scope, None, self.deadline).await?;
        input.event_id = Some(uuid::Uuid::new_v4().to_string());
        let (input, capsule, attestation) = {
            let transport = attempted_transport.clone();
            self.owned_work(move |recorder| {
                let (key_id, input_digest) = recorder.input_digest(&input)?;
                let mut capsule = IngressCapsule {
                    version: 3,
                    key_id: Some(key_id),
                    backend_namespace: recorder.lifetime.namespace().to_owned(),
                    scope,
                    lifetime: recorder.lifetime.token().to_owned(),
                    input_event_id: input.event_id.clone().context("ingress event identity missing")?,
                    input_key: input
                        .idempotency_key
                        .clone()
                        .context("durable ingress requires stable input key")?,
                    run_id: input.run_id.clone().context("durable ingress requires run identity")?,
                    input_digest,
                    authentication: String::new(),
                };
                capsule.authentication = recorder.sign(&capsule)?;
                capsule.validate_bounds()?;
                let repository = recorder
                    .memory
                    .recovery_repository()
                    .context("recovery repository unavailable")?;
                let key_id = capsule.key_id.as_deref().context("missing recovery key id")?;
                let mut attestation = pending_attestation(repository, key_id, &capsule, &input, surface, &transport)?;
                #[derive(serde::Serialize)]
                struct Payload<'a> {
                    prx_ingress_capsule: &'a IngressCapsule,
                    original_payload_json: Option<String>,
                }
                input.raw_payload_json = Some(serde_json::to_string(&Payload {
                    prx_ingress_capsule: &capsule,
                    original_payload_json: input.raw_payload_json.take(),
                })?);
                if !attestation.is_verified() {
                    crate::memory::ingress_recovery::verify_transport(repository, &input, &capsule, &mut attestation)?;
                }
                Ok((input, capsule, attestation))
            })
            .await?
        };
        // Only a fault of the store on this new row fails the append; it names
        // this run and the store for the operator.
        let appended = match admission {
            Some(admission) => {
                self.memory
                    .append_ingress_input_admitting(
                        input,
                        capsule.clone(),
                        self.lifetime.clone(),
                        self.deadline,
                        Some(attestation),
                        admission,
                    )
                    .await
            }
            None => {
                self.memory
                    .append_ingress_input(
                        input,
                        capsule.clone(),
                        self.lifetime.clone(),
                        self.deadline,
                        Some(attestation),
                    )
                    .await
            }
        }
        .with_context(|| self.diagnostic(&capsule.run_id))?;
        match appended {
            IngressAppendOutcome::Inserted(event) => {
                let verified = {
                    let capsule = capsule.clone();
                    let event = event.clone();
                    self.owned_work(move |recorder| recorder.verify(&capsule, &event))
                        .await?
                };
                // The owner settles this row in its own terminal commit (I3).
                settlement::register_owned_input(&capsule, verified, &self.lifetime);
                remaining(self.deadline)?;
                Ok(event)
            }
            IngressAppendOutcome::AlreadyAccepted(event) => {
                self.duplicate.store(true, std::sync::atomic::Ordering::Release);
                // A transport retry may have a fresh run UUID. Authenticate the
                // OLD capsule first; compare stable transport content separately.
                let old = capsule_from_event(&event)?;
                {
                    let old = old.clone();
                    let event = event.clone();
                    self.owned_work(move |recorder| recorder.verify(&old, &event).map(|_| ()))
                        .await?;
                }
                self.check_retry(&old, &attempted_transport).await?;
                Err(AlreadyAccepted.into())
            }
            IngressAppendOutcome::Tombstoned => {
                // The record was erased. Whatever the content, the stable key is
                // spent; no capsule exists to read and nothing executes.
                self.duplicate.store(true, std::sync::atomic::Ordering::Release);
                Err(AlreadyAccepted.into())
            }
        }
    }

    /// Compare a retry's stable transport content with the accepted v3 input
    /// through its authenticated attestation and the repository's keyed
    /// transport tag. Neither outcome executes anything.
    async fn check_retry(&self, old: &IngressCapsule, attempted_transport: &[u8]) -> anyhow::Result<()> {
        {
            let chain = RecoveryChain {
                workspace_id: old.scope.workspace_id.clone(),
                owner_id: old.scope.owner_id.clone(),
                source: old.scope.source.as_str().to_owned(),
                run_id: old.run_id.clone(),
            };
            let memory = Arc::clone(&self.memory);
            let old = old.clone();
            let attempted = attempted_transport.to_vec();
            return owned_store_read(&self.owner, move || {
                let receipt = memory
                    .recovery_repository()
                    .context("recovery repository unavailable")?
                    .read_recovery_receipt(&chain)?;
                // A v3 capsule always has an attestation. Absence never selects the
                // older digest compare: it refuses.
                let receipt = receipt.ok_or(crate::memory::ingress_recovery::IngressAttestationError::Missing)?;
                let facts = PendingFacts::parse(&receipt.pending_facts()?)?;
                facts.check_capsule(&old)?;
                let tag = RecoveryTag {
                    key_id: facts.key_id.clone(),
                    tag: hex::decode(&facts.transport_digest)?
                        .try_into()
                        .map_err(|_| anyhow::anyhow!("invalid attested transport tag length"))?,
                };
                let repository = memory
                    .recovery_repository()
                    .context("recovery repository unavailable")?;
                match repository.verify_recovery_mac(&tag, RecoveryMacDomain::TransportV3, &attempted) {
                    Ok(()) => Ok(()),
                    // An unusable key is not a conflict: surface it unchanged.
                    Err(error) if crate::memory::recovery_authority::is_key_unavailable(&error) => Err(error),
                    Err(_) => Err(IngressConflict.into()),
                }
            })
            .await;
        }
    }
    async fn recover(
        self: &Arc<Self>,
        scope: &IngressRecoveryScope,
        recovery: Option<&RecoveryScope>,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        let _barrier = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), self.barrier.lock())
            .await
            .context("ingress recovery barrier deadline elapsed")?;
        let namespace = self.lifetime.namespace().to_owned();
        let mut cursor = 0;
        loop {
            // No prior row can stop new input (I2). A failed scan settles
            // nothing and blocks nothing: the new row meets the store itself.
            let candidates = match self
                .memory
                .list_ingress_recovery_candidates(
                    scope,
                    self.lifetime.clone(),
                    if recovery.is_some() {
                        IngressRecoveryScan::IncludeUnconfirmed
                    } else {
                        IngressRecoveryScan::PendingOnly
                    },
                    cursor,
                    MAX_RECOVERY_PAGE,
                    deadline,
                )
                .await
            {
                Ok(candidates) => candidates,
                Err(error) => {
                    tracing::warn!(error = %crate::agent::diagnostics::error_class(&error),
                        "ingress recovery scan failed; new input continues");
                    return Ok(());
                }
            };
            if candidates.is_empty() || remaining(deadline).is_err() {
                return Ok(());
            }
            for candidate in candidates {
                if candidate.cursor <= cursor || candidate.capsule.scope != *scope {
                    tracing::warn!("ingress recovery scan returned an out-of-order or foreign row; the scan stops");
                    return Ok(());
                }
                cursor = candidate.cursor;
                let capsule = candidate.capsule;
                // The owner settles its own rows in their terminal commits.
                if capsule.lifetime == self.lifetime.token()
                    || settlement::quarantined_this_process(&namespace, &capsule)
                {
                    continue;
                }
                let outcome = match self.boxed_recover_row(scope, &capsule, recovery, deadline).await {
                    Ok(outcome) => outcome,
                    // Matrix row "K = no": this capsule's key is unusable. Write
                    // no marker, do not replay, leave it pending; the shared
                    // warning is emitted by the memory layer, once.
                    Err(failure) if crate::memory::recovery_authority::is_key_unavailable(&failure.error) => continue,
                    // The budget ran out inside the row: not a fault of the row.
                    Err(_) if remaining(deadline).is_err() => return Ok(()),
                    Err(failure) => {
                        tracing::debug!(error = %crate::agent::diagnostics::error_class(&failure.error),
                            cause = failure.cause.as_str(), "prior ingress row failed recovery");
                        if let Err(error) = self.boxed_record_quarantine(scope, &capsule, failure.cause).await {
                            tracing::warn!(error = %crate::agent::diagnostics::error_class(&error),
                                "ingress quarantine marker was not recorded; the row is retried after a restart");
                        }
                        RecoveryRowOutcome::Quarantined(failure.cause)
                    }
                };
                settlement::note_outcome(&namespace, &capsule, outcome);
            }
        }
    }

    /// One prior row of another lifetime. Recovery never runs or re-sends
    /// anything (I4); it only records the row's outcome. A row whose lifetime
    /// may still be live is never labelled (I5).
    async fn recover_row(
        self: &Arc<Self>,
        scope: &IngressRecoveryScope,
        capsule: &IngressCapsule,
        recovery: Option<&RecoveryScope>,
        deadline: Instant,
    ) -> Result<RecoveryRowOutcome, RowFailure> {
        let claim = match self
            .memory
            .claim_ingress_recovery(&scope.workspace_id, &capsule.lifetime, deadline)
            .await
        {
            Ok(Some(claim)) => Some(claim),
            Ok(None) => return Ok(RecoveryRowOutcome::SkippedLive),
            Err(error) if error.is::<IngressLockMissing>() => None,
            Err(error) => {
                return Err(RowFailure {
                    cause: QuarantineCause::LockUnusable,
                    error,
                });
            }
        };
        let event = self
            .memory
            .read_ingress_event(
                scope,
                &IngressEventLookup::EventId(capsule.input_event_id.clone()),
                deadline,
            )
            .await
            .at(QuarantineCause::InputUnreadable)?;
        let (base, cause) = match event {
            // The input is gone, or its capsule is: only the row's own capsule
            // remains to describe it.
            None => (
                settlement::capsule_evidence_base(capsule),
                Some(OrphanCause::InputMissing),
            ),
            Some(event) if !carries_capsule(&event) => (
                settlement::capsule_evidence_base(capsule),
                Some(OrphanCause::InputMissing),
            ),
            Some(event) => {
                let verified = {
                    let capsule = capsule.clone();
                    self.owned_work(move |recorder| recorder.verify(&capsule, &event)).await
                }
                .map_err(|error| RowFailure {
                    cause: QuarantineCause::of_input(&error),
                    error,
                })?;
                (verified, claim.is_none().then_some(OrphanCause::LockMissing))
            }
        };
        // An authenticated final upgrades the row (I6); a row without its
        // input has nothing to rejoin.
        let final_found = recovery.is_some()
            && cause != Some(OrphanCause::InputMissing)
            && self
                .memory
                .read_ingress_event(
                    scope,
                    &IngressEventLookup::IdempotencyKey(format!("turn:{}:final", capsule.run_id)),
                    deadline,
                )
                .await
                .at(QuarantineCause::TerminalUnreadable)?
                .is_some();
        let state = match recovery {
            Some(recovery) if final_found => {
                recovery
                    .rejoin_ingress_terminal(capsule, deadline, &self.owner)
                    .await
                    .map_err(|error| RowFailure {
                        cause: QuarantineCause::of_terminal(&error),
                        error,
                    })?;
                IngressRecoveryState::Reconciled
            }
            _ => IngressRecoveryState::Unconfirmed,
        };
        let outcome = match (state, cause) {
            (IngressRecoveryState::Unconfirmed, Some(cause)) => RecoveryRowOutcome::Orphaned(cause),
            _ => RecoveryRowOutcome::Settled,
        };
        if state == IngressRecoveryState::Unconfirmed
            && self
                .memory
                .read_ingress_event(
                    scope,
                    &IngressEventLookup::IdempotencyKey(format!("ingress:{}:unconfirmed", capsule.input_event_id)),
                    deadline,
                )
                .await
                .at(QuarantineCause::EvidenceRejected)?
                .is_some()
        {
            // Already recorded unconfirmed and still without a final: nothing
            // new to write or report. The scan keeps visiting the row so a
            // final that appears later still upgrades it to reconciled.
            return Ok(RecoveryRowOutcome::Unchanged);
        }
        let evidence = {
            let capsule = capsule.clone();
            self.owned_work(move |recorder| {
                let repository = recorder
                    .memory
                    .recovery_repository()
                    .context("recovery repository unavailable")?;
                settlement::settlement_evidence(repository, base, &capsule, state, cause, Settler::Successor)
            })
            .await
            .at(QuarantineCause::EvidenceRejected)?
        };
        let expected = evidence.clone();
        let orphan = claim.is_none();
        let commit = IngressRecoveryCommit {
            capsule: capsule.clone(),
            state,
            evidence,
            claim: claim.unwrap_or_else(|| IngressRecoveryClaim {
                lifetime: self.lifetime.clone(),
            }),
            deadline,
            cause,
        };
        let recorded = if orphan {
            self.memory.commit_orphaned_ingress_recovery(commit).await
        } else {
            self.memory.commit_ingress_recovery(commit).await
        }
        .at(QuarantineCause::EvidenceRejected)?;
        let confirmed = async {
            anyhow::ensure!(
                recorded.idempotency_key == expected.idempotency_key
                    && recorded.content == expected.content
                    && recorded.raw_payload_json == expected.raw_payload_json,
                "interruption evidence receipt differs from proposal"
            );
            let stored = self
                .memory
                .read_ingress_event(scope, &IngressEventLookup::EventId(recorded.event_id.clone()), deadline)
                .await?
                .context("interruption evidence readback missing")?;
            anyhow::ensure!(
                serde_json::to_value(stored)? == serde_json::to_value(&recorded)?,
                "interruption evidence is not durably confirmed"
            );
            Ok(())
        };
        confirmed.await.at(QuarantineCause::EvidenceRejected)?;
        Ok(outcome)
    }

    // `append` and service startup await recovery. Storing that state machine
    // in those futures overflows the test thread stack.
    #[inline(never)]
    fn boxed_recover<'a>(
        self: &'a Arc<Self>,
        scope: &'a IngressRecoveryScope,
        recovery: Option<&'a RecoveryScope>,
        deadline: Instant,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            self.recover(scope, recovery, deadline).await.map_err(|error| {
                if error.downcast_ref::<IngressRecoveryDiagnostic>().is_some() {
                    error
                } else {
                    error.context(self.diagnostic(self.run_id.get().map(String::as_str).unwrap_or("unassigned")))
                }
            })
        })
    }

    // The row and marker futures stay out of `recover` for the same reason.
    #[inline(never)]
    fn boxed_recover_row<'a>(
        self: &'a Arc<Self>,
        scope: &'a IngressRecoveryScope,
        capsule: &'a IngressCapsule,
        recovery: Option<&'a RecoveryScope>,
        deadline: Instant,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<RecoveryRowOutcome, RowFailure>> + Send + 'a>> {
        Box::pin(self.recover_row(scope, capsule, recovery, deadline))
    }

    #[inline(never)]
    fn boxed_record_quarantine<'a>(
        self: &'a Arc<Self>,
        scope: &'a IngressRecoveryScope,
        capsule: &'a IngressCapsule,
        cause: QuarantineCause,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>> {
        Box::pin(self.record_quarantine(scope, capsule, cause))
    }

    fn quarantine_key(capsule: &IngressCapsule) -> String {
        format!("ingress:{}:quarantine", capsule.input_event_id)
    }

    fn diagnostic(&self, run: &str) -> IngressRecoveryDiagnostic {
        IngressRecoveryDiagnostic {
            run_id: run.to_owned(),
            memory_store: self.workspace.join("memory/brain.db"),
        }
    }

    fn authenticated_quarantine_key(&self, capsule: &IngressCapsule) -> anyhow::Result<String> {
        let tag = self.slot_mac(
            capsule,
            RecoveryMacDomain::QuarantineKeyV3,
            &serde_json::to_vec(capsule)?,
        )?;
        Ok(format!("{}:{}", Self::quarantine_key(capsule), hex::encode(tag)))
    }

    fn verify_quarantine_marker(&self, event: &MessageEvent, capsule: &IngressCapsule) -> anyhow::Result<bool> {
        if event.event_type != "turn.ingress.quarantined"
            || event.run_id.as_deref() != Some(capsule.run_id.as_str())
            || event.causation_event_id.as_deref() != Some(capsule.input_event_id.as_str())
        {
            return Ok(false);
        }
        let Some(raw) = event.raw_payload_json.as_deref() else {
            return Ok(false);
        };
        let Ok(mut payload) = serde_json::from_str::<serde_json::Value>(raw) else {
            return Ok(false);
        };
        let Some(object) = payload.as_object_mut() else {
            return Ok(false);
        };
        let Some(tag) = object
            .remove("authentication")
            .and_then(|tag| tag.as_str().map(str::to_owned))
        else {
            return Ok(false);
        };
        let Ok(tag) = hex::decode(tag) else { return Ok(false) };
        Ok(payload.get("capsule") == Some(&serde_json::to_value(capsule)?)
            && payload.get("reason").and_then(serde_json::Value::as_str).is_some()
            && self.verify_slot(
                capsule,
                RecoveryMacDomain::QuarantineV3,
                &serde_json::to_vec(&payload)?,
                &tag,
            )?)
    }

    async fn quarantine_marker_present(
        self: &Arc<Self>,
        scope: &IngressRecoveryScope,
        capsule: &IngressCapsule,
    ) -> anyhow::Result<bool> {
        let authenticated = {
            let capsule = capsule.clone();
            self.owned_work(move |recorder| recorder.authenticated_quarantine_key(&capsule))
                .await?
        };
        for key in [Self::quarantine_key(capsule), authenticated] {
            if let Some(event) = self
                .memory
                .find_owned_message_event_by_idempotency_key(&scope.workspace_id, &scope.owner_id, &key)
                .await?
            {
                let verified = {
                    let event = event.clone();
                    let capsule = capsule.clone();
                    self.owned_work(move |recorder| recorder.verify_quarantine_marker(&event, &capsule))
                        .await?
                };
                if verified {
                    return Ok(true);
                }
                let should_warn = self.warned_markers.lock().insert(event.event_id.clone());
                if should_warn {
                    tracing::warn!(run_id = %capsule.run_id,
                        marker_id = %event.event_id,
                        brain_db = %self.workspace.join("memory/brain.db").display(),
                        "ignored unauthenticated ingress quarantine marker; recovery will proceed; remove the unauthenticated marker row or rerun ingress recovery");
                }
            }
        }
        Ok(false)
    }

    /// Leave the row in place and record why it was quarantined. The marker
    /// carries the cause code only: no user content, no error text and no key
    /// material.
    async fn record_quarantine(
        self: &Arc<Self>,
        scope: &IngressRecoveryScope,
        capsule: &IngressCapsule,
        cause: QuarantineCause,
    ) -> anyhow::Result<()> {
        if self.quarantine_marker_present(scope, capsule).await? {
            return Ok(());
        }
        let primary = Self::quarantine_key(capsule);
        let key = if self
            .memory
            .find_owned_message_event_by_idempotency_key(&scope.workspace_id, &scope.owner_id, &primary)
            .await?
            .is_some()
        {
            let capsule = capsule.clone();
            self.owned_work(move |recorder| recorder.authenticated_quarantine_key(&capsule))
                .await?
        } else {
            primary
        };
        let mut payload = serde_json::json!({"capsule": capsule, "reason": cause.as_str()});
        let payload_bytes = serde_json::to_vec(&payload)?;
        let capsule_for_mac = capsule.clone();
        let authentication = hex::encode(
            self.owned_work(move |recorder| {
                recorder.slot_mac(&capsule_for_mac, RecoveryMacDomain::QuarantineV3, &payload_bytes)
            })
            .await?,
        );
        payload
            .as_object_mut()
            .context("quarantine payload is not an object")?
            .insert("authentication".into(), authentication.into());
        let recorded = self
            .memory
            .append_message_event(MessageEventInput {
                agent_partition: None,
                event_id: None,
                idempotency_key: Some(key.clone()),
                workspace_id: scope.workspace_id.clone(),
                owner_id: Some(scope.owner_id.clone()),
                source: scope.source.clone(),
                channel: None,
                session_key: None,
                parent_session_key: None,
                run_id: Some(capsule.run_id.clone()),
                parent_run_id: None,
                agent_id: None,
                persona_id: None,
                sender: None,
                recipient: None,
                role: "event".to_owned(),
                event_type: "turn.ingress.quarantined".to_owned(),
                subject: None,
                goal_id: None,
                causation_event_id: Some(capsule.input_event_id.clone()),
                correlation_id: None,
                attempt_id: None,
                lease_epoch: None,
                config_generation_id: None,
                config_source_revision: None,
                content: format!("turn.ingress.quarantined {}", cause.as_str()),
                raw_payload_json: Some(serde_json::to_string(&payload)?),
                visibility: MemoryVisibility::System,
            })
            .await?;
        let verified = {
            let recorded = recorded.clone();
            let capsule = capsule.clone();
            self.owned_work(move |recorder| recorder.verify_quarantine_marker(&recorded, &capsule))
                .await?
        };
        anyhow::ensure!(
            recorded.idempotency_key.as_deref() == Some(key.as_str()) && verified,
            "quarantine marker was not recorded"
        );
        Ok(())
    }
}

/// The v3 attestation for a new input: the keyed transport and stable-key tags
/// and the closed facts that bind them to the exact capsule.
fn pending_attestation(
    repository: &dyn RecoveryRepository,
    key_id: &str,
    capsule: &IngressCapsule,
    input: &MessageEventInput,
    surface: crate::tools::capability::turn_state::TurnSurfaceKind,
    transport_bytes: &[u8],
) -> anyhow::Result<IngressAttestation> {
    use base64::Engine as _;
    let transport = repository.recovery_mac(Some(key_id), RecoveryMacDomain::TransportV3, transport_bytes)?;
    let input_key = repository.recovery_mac(
        Some(key_id),
        RecoveryMacDomain::InputKeyV3,
        capsule.input_key.as_bytes(),
    )?;
    let facts = PendingFacts {
        v: 1,
        namespace: capsule.backend_namespace.clone(),
        workspace_id: capsule.scope.workspace_id.clone(),
        owner_id: capsule.scope.owner_id.clone(),
        source: capsule.scope.source.as_str().to_owned(),
        channel: input.channel.clone(),
        session_key: input.session_key.clone(),
        surface: surface.as_str().to_owned(),
        // Sentinel: None ⇒ 0; see PendingFacts::generation.
        generation: input.config_generation_id.unwrap_or(0),
        lifetime: capsule.lifetime.clone(),
        input_event_id: capsule.input_event_id.clone(),
        input_key: capsule.input_key.clone(),
        capsule_version: capsule.version,
        capsule: base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(capsule)?),
        input_digest: capsule.input_digest.clone(),
        transport_digest: hex::encode(transport.tag),
        input_key_digest: hex::encode(input_key.tag),
        key_id: key_id.to_owned(),
    };
    Ok(IngressAttestation::new(
        serde_json::to_vec(&facts)?,
        transport,
        input_key,
    ))
}

/// Whether an input event may still carry its capsule. A payload that does
/// not parse might: it is verified (and quarantined) rather than orphaned.
fn carries_capsule(event: &MessageEvent) -> bool {
    event.raw_payload_json.as_deref().is_some_and(|raw| {
        serde_json::from_str::<serde_json::Value>(raw)
            .map_or(true, |payload| payload.get("prx_ingress_capsule").is_some())
    })
}

fn capsule_from_event(event: &MessageEvent) -> anyhow::Result<IngressCapsule> {
    let raw = event
        .raw_payload_json
        .as_deref()
        .context("input already accepted without a recoverable capsule")?;
    anyhow::ensure!(raw.len() <= MAX_RECOVERY_EVENT_BYTES, "oversized ingress payload");
    let value: serde_json::Value = serde_json::from_str(raw)?;
    IngressCapsule::decode(&serde_json::to_string(
        value
            .get("prx_ingress_capsule")
            .context("input already accepted without a recoverable capsule")?,
    )?)
}
fn original_input(event: &MessageEvent, capsule: &IngressCapsule) -> anyhow::Result<MessageEventInput> {
    anyhow::ensure!(
        event.workspace_id == capsule.scope.workspace_id
            && event.owner_id.as_deref() == Some(capsule.scope.owner_id.as_str())
            && event.source == capsule.scope.source
            && event.event_id == capsule.input_event_id
            && event.run_id.as_deref() == Some(capsule.run_id.as_str())
            && event.idempotency_key.as_deref() == Some(capsule.input_key.as_str())
            && event.role == "user"
            && event.event_type == "message.created",
        "ingress receipt identity mismatch"
    );
    let mut value = serde_json::to_value(event)?;
    let payload: serde_json::Value = serde_json::from_str(
        event
            .raw_payload_json
            .as_deref()
            .context("ingress capsule payload missing")?,
    )?;
    let stored = capsule_from_event(event)?;
    anyhow::ensure!(
        serde_json::to_value(stored)? == serde_json::to_value(capsule)?,
        "ingress projection differs from input capsule"
    );
    *value
        .get_mut("raw_payload_json")
        .context("ingress source projection lacks its payload field")? = payload
        .get("original_payload_json")
        .context("original ingress payload missing")?
        .clone();
    Ok(serde_json::from_value(value)?)
}

/// Blocking operations remain registered until the actual closure exits.
async fn owned_store_operation<T: Send + 'static>(
    owner: &Arc<super::turn_cleanup::CleanupTracker>,
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let ticket = owner.register(tokio_util::sync::CancellationToken::new())?;
    let dispatcher = tracing::dispatcher::get_default(|dispatcher| dispatcher.clone());
    crate::runtime::blocking::spawn_blocking(move || {
        let _dispatch = tracing::dispatcher::set_default(&dispatcher);
        let result = work();
        ticket.finish(result.is_ok());
        result
    })
    .await?
}

/// A completed read error is evidence failure, not an unfinished write.
/// The owning recovery operation still decides whether that failure quarantines admission.
pub(crate) async fn owned_store_read<T: Send + 'static>(
    owner: &Arc<super::turn_cleanup::CleanupTracker>,
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    owned_store_operation(owner, move || Ok(work())).await?
}

fn recorders() -> &'static parking_lot::Mutex<Vec<std::sync::Weak<IngressRecorder>>> {
    static RECORDERS: std::sync::OnceLock<parking_lot::Mutex<Vec<std::sync::Weak<IngressRecorder>>>> =
        std::sync::OnceLock::new();
    RECORDERS.get_or_init(Default::default)
}
fn register_recorder(recorder: &Arc<IngressRecorder>) -> anyhow::Result<()> {
    let mut registry = recorders().lock();
    registry.retain(|item| item.strong_count() > 0);
    anyhow::ensure!(registry.len() < 128, "active ingress recovery capacity exhausted");
    registry.push(Arc::downgrade(recorder));
    Ok(())
}
/// Recover matching pinned recorders without a decision service. Historical
/// terminal repair uses the optional evidence store carried by the scope.
pub(crate) async fn recovery_ready(recovery: Arc<RecoveryScope>) -> anyhow::Result<()> {
    if !recovery.ingress_recovery_enabled() {
        return Ok(());
    }
    let active = {
        let mut registry = recorders().lock();
        registry.retain(|item| item.strong_count() > 0);
        registry.iter().filter_map(std::sync::Weak::upgrade).collect::<Vec<_>>()
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    for recorder in active {
        let Some((scope, surface)) = recorder.source.get() else {
            continue;
        };
        if !recovery.accepts_ingress_recovery(&recorder.memory, &scope.workspace_id, *surface) {
            continue;
        }
        let scope = scope.clone();
        let recovery = Arc::clone(&recovery);
        let ownership = recorder.owner.register(tokio_util::sync::CancellationToken::new())?;
        let (sent, received) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = recorder.boxed_recover(&scope, Some(&recovery), deadline).await;
            ownership.finish(result.is_ok());
            let _ = sent.send(result);
        });
        received
            .await
            .context("ingress recovery worker ended without a receipt")??;
    }
    Ok(())
}

/// Called after real publication and again before source-bound admission, so a
/// cold startup can consume final evidence that pre-proof reception could not.
pub(crate) async fn service_ready(
    service: &crate::runtime::turn_publication::TurnRuntimeService,
) -> anyhow::Result<()> {
    recovery_ready(service.runtime_holder().recovery_scope()).await
}

fn recovery_gate(lifetime: &Arc<dyn IngressLifetime>) -> anyhow::Result<Arc<tokio::sync::Mutex<()>>> {
    type Gate = (
        std::sync::Weak<dyn IngressLifetime>,
        std::sync::Weak<tokio::sync::Mutex<()>>,
    );
    static GATES: std::sync::OnceLock<parking_lot::Mutex<Vec<Gate>>> = std::sync::OnceLock::new();
    let mut gates = GATES.get_or_init(Default::default).lock();
    gates.retain(|(owner, gate)| owner.strong_count() > 0 && gate.strong_count() > 0);
    for (owner, gate) in gates.iter() {
        if let (Some(owner), Some(gate)) = (owner.upgrade(), gate.upgrade()) {
            if Arc::ptr_eq(&owner, lifetime) {
                return Ok(gate);
            }
        }
    }
    anyhow::ensure!(gates.len() < 128, "ingress recovery gate capacity exhausted");
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    gates.push((Arc::downgrade(lifetime), Arc::downgrade(&gate)));
    Ok(gate)
}

#[cfg(test)]
mod tests;

mod authority;
mod settlement;
pub(crate) mod status;
pub(crate) use authority::{SettledTerminalFacts, SkillObservation};
pub(crate) use settlement::{
    QuarantineCause, RecoveryRowOutcome, commit_admission_failure, owner_settled, owner_settlement,
};
use settlement::{RowFailure, RowStep as _, Settler};

#[cfg(test)]
mod authority_tests;
#[cfg(test)]
pub(crate) use authority_tests::backend_memory;

#[cfg(test)]
pub(crate) mod tombstone_fixture;
