//! Bounded event batches with per-input isolation and one durable commit.
use super::{MessageEvent, MessageEventInput, SqliteMemory};
use crate::memory::traits::MESSAGE_EVENT_BATCH_LIMIT;

// Bound background write amplification across independent workspaces without
// putting selected reads, scalar/Applied writes or accounting behind this gate.
static BACKGROUND_BATCHES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

impl SqliteMemory {
    pub(super) async fn append_event_batch(&self, inputs: Vec<MessageEventInput>) -> Vec<anyhow::Result<MessageEvent>> {
        let count = inputs.len();
        if count == 0 {
            return Vec::new();
        }
        if count > MESSAGE_EVENT_BATCH_LIMIT {
            return inputs
                .iter()
                .map(|_| Err(anyhow::anyhow!("message event batch exceeds capacity")))
                .collect();
        }
        let permit = match BACKGROUND_BATCHES.acquire().await {
            Ok(permit) => permit,
            Err(error) => {
                return (0..count)
                    .map(|_| Err(anyhow::anyhow!("message event batch admission failed: {error}")))
                    .collect();
            }
        };
        let pool = self.pool.clone();
        let event_project_id = self.effective_read_scope().0;
        let key_root = self.db_path.parent().map(std::path::Path::to_path_buf);
        let result =
            crate::runtime::blocking::spawn_blocking(move || -> anyhow::Result<Vec<anyhow::Result<MessageEvent>>> {
                // The blocking owner retains admission through the real
                // commit even if its async caller is cancelled.
                let _permit = permit;
                let connection = pool.write();
                let tx = rusqlite::Transaction::new_unchecked(&connection, rusqlite::TransactionBehavior::Immediate)?;
                let mut results = Vec::with_capacity(count);
                for input in inputs {
                    if let Err(error) = input.validate() {
                        results.push(Err(error));
                        continue;
                    }
                    // The same backend-wide fence as the scalar append, per qualifying row.
                    match super::recovery_authority::stable_key_fence(&tx, key_root.as_deref(), &input) {
                        Ok(super::recovery_authority::Fence::Clear) => {}
                        Ok(super::recovery_authority::Fence::Tombstoned) => {
                            results.push(Err(crate::memory::ingress_recovery::StableKeyTombstoned.into()));
                            continue;
                        }
                        Err(error) => {
                            results.push(Err(error));
                            continue;
                        }
                    }
                    tx.execute_batch("SAVEPOINT message_event_batch_item;")?;
                    match Self::append_event_row_with_project(&tx, input, false, event_project_id.as_deref()) {
                        Ok((event, _)) => {
                            tx.execute_batch("RELEASE message_event_batch_item;")?;
                            results.push(Ok(event));
                        }
                        Err(error) => {
                            tx.execute_batch(
                                "ROLLBACK TO message_event_batch_item; RELEASE message_event_batch_item;",
                            )?;
                            results.push(Err(error));
                        }
                    }
                }
                tx.commit()?;
                Ok(results)
            })
            .await
            .map_err(anyhow::Error::from)
            .and_then(std::convert::identity);
        match result {
            Ok(results) => results,
            Err(error) => (0..count)
                .map(|_| Err(anyhow::anyhow!("message event batch storage failed: {error}")))
                .collect(),
        }
    }
}
