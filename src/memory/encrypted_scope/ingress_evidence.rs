//! The sealed content of the evidence row an ingress recovery commit writes.

use super::EncryptedScope;
use super::seal_format::EventPart;

impl EncryptedScope {
    /// Seal the content of an ingress recovery's evidence row. A replay onto
    /// the evidence row already stored under the same idempotency key keeps
    /// that row's ciphertext when it is this scope's seal of the same content
    /// (it opens under the row's own record id to exactly this content), so
    /// the store's exact readback of the evidence compares equal. Any other
    /// stored row, and every other field of the evidence, is compared by the
    /// store as before; a row without a key is sealed fresh.
    pub(super) async fn seal_ingress_evidence(
        &self,
        evidence: &mut crate::memory::MessageEventInput,
    ) -> anyhow::Result<()> {
        let stored = match evidence.idempotency_key.as_deref() {
            Some(key) => {
                self.inner
                    .find_message_event_by_idempotency_key(&evidence.workspace_id, key)
                    .await?
            }
            None => None,
        };
        match stored {
            Some(stored)
                if self
                    .open_event_part(
                        stored.idempotency_key.as_deref(),
                        &stored.event_id,
                        EventPart::Content,
                        &stored.content,
                    )
                    .is_some_and(|plain| plain == evidence.content) =>
            {
                evidence.content = stored.content;
            }
            _ => self.seal_event_content(evidence)?,
        }
        Ok(())
    }
}
