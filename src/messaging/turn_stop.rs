//! How a mailbox-woken owner-session turn ended when a process stop, a user
//! cancel or an erase cut it off, and the restart notice of its replay.
//!
//! A turn that a graceful process stop cuts off after its first row is marked
//! in its receipt (`interrupted_runs`) while it still holds its stop ticket, so
//! the next start redelivers the message with a notice in its request. The
//! replay bound ends a loop of stops on one message; it refuses no action.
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
