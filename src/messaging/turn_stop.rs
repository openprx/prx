//! How a mailbox-woken owner-session turn ended when a process stop, a user
//! cancel or an erase cut it off, and the restart notice of its replay.
//!
//! A turn that a graceful process stop cuts off after its first row is marked
//! in its receipt (`interrupted_runs`) while it still holds its stop ticket, so
//! the next start redelivers the message with a notice in its request. The
//! replay bound ends a loop of stops on one message; it refuses no action.
use super::runtime::{MessageInput, MessagingRuntime};
use std::sync::Arc;

/// How many times one message is replayed after a process stop cut its woken
/// turn off. The redelivery query compares against the same value.
pub(crate) const MAX_SHUTDOWN_REPLAYS: usize = 2;

/// The result of recording a stop on the receipt of a woken turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopMark {
    /// No run of this adoption wrote its first row: the message waits as it
    /// does today. Nothing was written.
    NotStarted,
    /// A run of this adoption stored its reply. Nothing was written.
    Answered,
    /// A run of this adoption ended as failed. Nothing was written.
    Failed,
    /// The interrupted runs were recorded; the message is replayed.
    Marked { attempts: usize },
    /// The interrupted runs were recorded past the bound; the message no
    /// longer waits.
    LimitReached { attempts: usize },
}

/// How a woken turn ended when its process stopped or its token was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopOutcome {
    /// Cut (or refused admission) before its first row: it runs at the next start.
    Deferred,
    /// Cut after its first row and marked: it is replayed at the next start.
    Replay { attempt: usize },
    /// It had stored its reply before the stop: not replayed.
    Answered,
    /// Cut again past the replay bound: the message stays unanswered.
    LimitReached { attempts: usize },
    /// The mark could not be written: not replayed.
    MarkFailed,
    /// Cancelled by the user or an erase while the process kept running.
    Cancelled,
}

impl StopOutcome {
    /// One log line for this outcome, at the level the outcome warrants.
    pub(crate) fn log(self) {
        match self {
            Self::Deferred => {
                tracing::info!("session mailbox turn stopped by shutdown before it started; it runs at the next start");
            }
            Self::Replay { attempt } => {
                tracing::info!(
                    attempt,
                    "session mailbox turn interrupted by shutdown; it is replayed at the next start"
                );
            }
            Self::Answered => tracing::info!("session mailbox turn had answered before shutdown; not replayed"),
            Self::LimitReached { attempts } => tracing::warn!(
                attempts,
                "session mailbox turn interrupted by shutdown again; replay limit reached, the message stays unanswered in history"
            ),
            Self::MarkFailed => {
                tracing::warn!("session mailbox turn interrupted by shutdown; replay mark not recorded, not replayed");
            }
            Self::Cancelled => tracing::info!("session mailbox turn cancelled"),
        }
    }
}

/// The error a woken turn's callback returns when [`classify`] named its end.
#[derive(Debug, thiserror::Error)]
#[error("session mailbox turn stopped: {0:?}")]
pub(crate) struct MailboxTurnStopped(pub StopOutcome);

/// The outcome of a woken turn whose work returned an error, `None` when the
/// error is an ordinary failure. `cancelled` is whether the turn's token was
/// cancelled. While the process is stopping, the stop is recorded on the
/// message's receipt first; the caller still holds its stop ticket, so the
/// write ends before the stop drain does.
pub(crate) async fn classify(runtime: &Arc<MessagingRuntime>, input: &MessageInput, cancelled: bool) -> Option<StopOutcome> {
    if !cancelled {
        return None;
    }
    if !crate::runtime::shutdown::is_stopping() {
        return Some(StopOutcome::Cancelled);
    }
    let Some(adopted) = input.receipt.adopted_message_event_id else {
        tracing::debug!("session mailbox replay mark has no adoption row");
        return Some(StopOutcome::MarkFailed);
    };
    let store = Arc::clone(runtime);
    let address = input.message.to.clone();
    let scope = input.scope_id();
    let row = input.receipt.row_id;
    let marked = crate::runtime::blocking::spawn_blocking(move || {
        store.store.mark_shutdown_interrupted(scope, &address, row, adopted)
    })
    .await;
    match marked {
        Ok(Ok(StopMark::NotStarted)) => Some(StopOutcome::Deferred),
        Ok(Ok(StopMark::Answered)) => Some(StopOutcome::Answered),
        Ok(Ok(StopMark::Failed)) => None,
        Ok(Ok(StopMark::Marked { attempts })) => Some(StopOutcome::Replay { attempt: attempts }),
        Ok(Ok(StopMark::LimitReached { attempts })) => Some(StopOutcome::LimitReached { attempts }),
        Ok(Err(error)) => {
            tracing::debug!(
                error = %crate::agent::diagnostics::error_class(&error),
                "session mailbox replay mark write failed"
            );
            Some(StopOutcome::MarkFailed)
        }
        Err(error) => {
            tracing::debug!(
                error = %crate::agent::diagnostics::error_class(&error),
                "session mailbox replay mark task failed"
            );
            Some(StopOutcome::MarkFailed)
        }
    }
}
