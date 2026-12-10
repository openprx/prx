//! Postgres `Memory` method bodies: ingress group.
use crate::memory::postgres::PostgresMemory;
use crate::memory::traits::{MessageEvent, MessageEventInput};
use anyhow::{Context, Result};
use std::sync::Arc;
use std::time::Instant;

impl PostgresMemory {
    pub(super) async fn acquire_ingress_lifetime_impl(
        &self,
        workspace_id: &str,
        token: &str,
        deadline: Instant,
    ) -> Result<Arc<dyn crate::memory::ingress_recovery::IngressLifetime>> {
        let entry = self.ingress_owners.cell(workspace_id)?;
        let _gate = tokio::time::timeout_at(
            tokio::time::Instant::from_std(deadline),
            entry.init_gate.clone().lock_owned(),
        )
        .await
        .context("PostgreSQL ingress initialization deadline elapsed")?;
        let lifetime = if let Some(lifetime) = entry.cell.get() {
            lifetime.clone()
        } else {
            let lifetime = self
                .new_ingress_lifetime(workspace_id, token, deadline, false)
                .await?
                .context("ingress lifetime lock unavailable")?;
            entry
                .cell
                .set(lifetime.clone())
                .map_err(|_| anyhow::anyhow!("ingress lifetime initialized concurrently"))?;
            lifetime
        };
        lifetime.validate(deadline).await?;
        Ok(lifetime)
    }

    pub(super) async fn append_ingress_input_impl(
        &self,
        input: MessageEventInput,
        capsule: crate::memory::ingress_recovery::IngressCapsule,
        lifetime: Arc<dyn crate::memory::ingress_recovery::IngressLifetime>,
        deadline: Instant,
        attestation: Option<crate::memory::ingress_recovery::IngressAttestation>,
    ) -> Result<crate::memory::ingress_recovery::IngressAppendOutcome> {
        use crate::memory::ingress_recovery::{AtomicIngressMutation, IngressAppendOutcome};
        // No recovery repository here: an attestation is refused, never dropped.
        crate::memory::ingress_recovery::refuse_attestation(attestation.as_ref())?;
        let (event, inserted) = self
            .ingress_append_atomic(
                input,
                AtomicIngressMutation::Input {
                    capsule,
                    lifetime,
                    deadline,
                    attestation,
                },
            )
            .await?;
        Ok(if inserted {
            IngressAppendOutcome::Inserted(event)
        } else {
            IngressAppendOutcome::AlreadyAccepted(event)
        })
    }

    pub(super) async fn list_ingress_recovery_candidates_impl(
        &self,
        scope: &crate::memory::ingress_recovery::IngressRecoveryScope,
        current: Arc<dyn crate::memory::ingress_recovery::IngressLifetime>,
        phase: crate::memory::ingress_recovery::IngressRecoveryScan,
        after_id: i64,
        limit: usize,
        deadline: Instant,
    ) -> Result<Vec<crate::memory::ingress_recovery::IngressRecoveryCandidate>> {
        self.ingress_candidates(scope, current, phase, after_id, limit, deadline)
            .await
    }

    pub(super) async fn read_ingress_event_impl(
        &self,
        scope: &crate::memory::ingress_recovery::IngressRecoveryScope,
        lookup: &crate::memory::ingress_recovery::IngressEventLookup,
        deadline: Instant,
    ) -> Result<Option<MessageEvent>> {
        self.ingress_read(scope, lookup, deadline).await
    }

    pub(super) async fn claim_ingress_recovery_impl(
        &self,
        workspace_id: &str,
        token: &str,
        deadline: Instant,
    ) -> Result<Option<crate::memory::ingress_recovery::IngressRecoveryClaim>> {
        Ok(self
            .new_ingress_lifetime(workspace_id, token, deadline, true)
            .await?
            .map(|lifetime| crate::memory::ingress_recovery::IngressRecoveryClaim { lifetime }))
    }

    pub(super) async fn commit_ingress_recovery_impl(
        &self,
        commit: crate::memory::ingress_recovery::IngressRecoveryCommit,
    ) -> Result<MessageEvent> {
        self.ingress_append_atomic(
            commit.evidence.clone(),
            crate::memory::ingress_recovery::AtomicIngressMutation::Recovery(commit),
        )
        .await
        .map(|(event, _)| event)
    }

    pub(super) async fn append_message_event_until_impl(
        &self,
        input: MessageEventInput,
        deadline: Instant,
    ) -> Result<MessageEvent> {
        self.ingress_repair_append(input, deadline).await
    }

    pub(super) async fn project_console_message_until_impl(
        &self,
        event: &MessageEvent,
        deadline: Instant,
    ) -> Result<()> {
        self.ingress_repair_console(event, deadline).await
    }

    pub(super) async fn append_message_event_impl(&self, input: MessageEventInput) -> anyhow::Result<MessageEvent> {
        self.append_message_event_ordinary(input).await
    }
}
