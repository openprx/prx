//! Explicit parent-side IPC/store binding. No production factory registers it.
//! The owning controller keeps this object through worker/pipe join, and its
//! erase drainer cancels and joins that owner before dropping the scope lease.
use super::protocol::{WorkerControlFrame, WorkerOutputFrame};
use crate::memory::sqlite::mailbox::{MailboxDelivery, MailboxExecution, SqliteMailbox};
use crate::messaging::mailbox::{
    MailboxAuthority, MailboxError, MailboxReceipt, MailboxResult, MailboxScope, MailboxSendState,
};
use crate::messaging::{DeliveryState, InheritedProvenance, SessionAddr};
use std::collections::HashMap;
use uuid::Uuid;

pub struct WorkerMailboxParent {
    store: SqliteMailbox,
    worker: SessionAddr,
    worker_scope: MailboxScope,
    parent: SessionAddr,
    parent_scope: MailboxScope,
    incoming: MailboxAuthority,
    inherited: Option<InheritedProvenance>,
    pending: HashMap<Uuid, MailboxDelivery>,
    _execution: MailboxExecution,
}
impl WorkerMailboxParent {
    pub fn new(
        store: SqliteMailbox,
        worker: SessionAddr,
        worker_scope: MailboxScope,
        parent: SessionAddr,
        parent_scope: MailboxScope,
        run: String,
        inherited: Option<InheritedProvenance>,
    ) -> MailboxResult<Self> {
        if worker_scope.workspace_id != parent_scope.workspace_id {
            return Err(crate::messaging::mailbox::unauthorized(
                crate::messaging::mailbox::UnauthorizedReason::WorkerScopeMismatch,
            ));
        }
        store.validate_scope(&parent_scope, &parent)?;
        let mut incoming = MailboxAuthority::local(worker_scope.workspace_id.clone(), worker.clone(), parent.clone())?;
        if let Some(inherited) = &inherited {
            incoming = incoming.inherit_remote(inherited);
        }
        let execution = store.execution_guard(&worker_scope, &worker, run)?;
        Ok(Self {
            store,
            worker,
            worker_scope,
            parent,
            parent_scope,
            incoming,
            inherited,
            pending: HashMap::new(),
            _execution: execution,
        })
    }
    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        self.pending.len()
    }

    #[cfg(test)]
    pub(crate) fn into_pending(self) -> HashMap<Uuid, MailboxDelivery> {
        self.pending
    }

    pub(crate) fn finish_adopt(
        &mut self,
        message_id: Uuid,
        result: MailboxResult<MailboxReceipt>,
    ) -> MailboxResult<Option<MailboxReceipt>> {
        if !matches!(
            &result,
            Err(MailboxError::SeqConflict | MailboxError::Storage | MailboxError::CorruptState)
        ) {
            self.pending.remove(&message_id);
        }
        match result {
            Ok(receipt) => Ok(Some(receipt)),
            Err(MailboxError::StaleRun) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Hold the delivery lease through the actual queue and wire handoff.
    pub fn next_delivery(&mut self) -> MailboxResult<Option<WorkerControlFrame>> {
        let Some(delivery) = self.store.deliver(&self.worker_scope, &self.worker)? else {
            return Ok(None);
        };
        let id = delivery.message().id;
        if self.pending.contains_key(&id) {
            return Err(MailboxError::CorruptState);
        }
        let frame = WorkerControlFrame::Message {
            envelope: Box::new(delivery.message().clone()),
        };
        self.pending.insert(id, delivery);
        Ok(Some(frame))
    }
    /// A worker's asserted `from` never supplies identity. The spawning
    /// parent's sealed address and inherited context own publishing authority.
    pub fn receive(&mut self, frame: WorkerOutputFrame) -> MailboxResult<Option<MailboxReceipt>> {
        match frame {
            WorkerOutputFrame::Message { envelope } => {
                let mut message = *envelope;
                // The authenticated parent is the worker sender's proxy.
                message.to_pin = self.store.recipient_pin(
                    &self.incoming,
                    &self.parent_scope,
                    &crate::chat::sessions::child::ChildSessionRegistry::canonical_session_key(&self.parent)
                        .map_err(|_| MailboxError::InvalidAddress)?,
                )?;
                let published = self.store.publish(
                    &self.incoming,
                    message.clone(),
                    &self.worker_scope,
                    i64::MAX,
                    self.inherited.as_ref(),
                )?;
                if published.state == MailboxSendState::Failed {
                    return Err(MailboxError::Fenced);
                }
                message.seq = published.seq;
                if let Some(inherited) = &self.inherited {
                    crate::messaging::stamp_outbound(&inherited.chain, &mut message);
                }
                let accepted = self.store.accept(&self.incoming, message)?;
                self.store
                    .acknowledge(&self.worker_scope, &self.parent, published.message_id, accepted.state)?;
                Ok(Some(accepted))
            }
            WorkerOutputFrame::Ack { message_id, state } => {
                let Some(delivery) = self.pending.get(&message_id) else {
                    tracing::debug!(message_id = %crate::agent::diagnostics::text_class(&message_id.to_string()), "worker acknowledgment has no pending delivery");
                    return Ok(None);
                };
                if state == DeliveryState::Consumed {
                    let result = self.store.adopt(delivery);
                    let Some(adopted) = self.finish_adopt(message_id, result)? else {
                        return Ok(None);
                    };
                    self.inherited = adopted.remote.clone().map(|remote| InheritedProvenance {
                        remote,
                        chain: adopted.chain.clone(),
                    });
                    self.incoming = MailboxAuthority::local(
                        self.worker_scope.workspace_id.clone(),
                        self.worker.clone(),
                        self.parent.clone(),
                    )?;
                    if let Some(inherited) = &self.inherited {
                        self.incoming = self.incoming.clone().inherit_remote(inherited);
                    }
                    self.store
                        .acknowledge(&self.parent_scope, &self.worker, message_id, adopted.state)?;
                } else {
                    self.store
                        .acknowledge(&self.parent_scope, &self.worker, message_id, state)?;
                }
                Ok(None)
            }
            WorkerOutputFrame::BrokerCall { .. }
            | WorkerOutputFrame::BrokerCancel { .. }
            | WorkerOutputFrame::ApprovalRequest(_)
            | WorkerOutputFrame::ApprovalWithdraw { .. }
            | WorkerOutputFrame::ProcessGroupStarted { .. } => Err(crate::messaging::mailbox::unauthorized(
                crate::messaging::mailbox::UnauthorizedReason::WorkerSenderMismatch,
            )),
        }
    }
}
