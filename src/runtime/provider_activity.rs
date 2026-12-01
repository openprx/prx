//! Provider calls of one running turn, for a surface that keeps the turn
//! visibly alive while it waits on a silent provider.
//!
//! A surface wraps its turn in [`scope`]; the provider round of that turn
//! marks each call with [`begin_call`] for as long as the call runs. Only the
//! turn's own task sees the scope: a call made on another task (a spawned
//! child) is not counted. Without a scope nothing is recorded.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::time::Instant;

/// The provider calls of one turn that are in flight.
#[derive(Debug, Default)]
pub(crate) struct TurnProviderCalls {
    in_flight: AtomicUsize,
    /// Start of the latest call.
    last_start: parking_lot::Mutex<Option<Instant>>,
    started: tokio::sync::Notify,
}

impl TurnProviderCalls {
    /// The start of the latest call while at least one call is in flight;
    /// `None` while the turn waits on nothing from its provider.
    pub(crate) fn waiting_since(&self) -> Option<Instant> {
        if self.in_flight.load(Ordering::Acquire) == 0 {
            return None;
        }
        *self.last_start.lock()
    }

    /// Resolves when a call of the turn starts after this was polled.
    pub(crate) async fn call_started(&self) {
        self.started.notified().await;
    }
}

tokio::task_local! {
    static TURN_PROVIDER_CALLS: Arc<TurnProviderCalls>;
}

/// Run `future` with `calls` counting its provider calls.
pub(crate) async fn scope<F: Future>(calls: Arc<TurnProviderCalls>, future: F) -> F::Output {
    TURN_PROVIDER_CALLS.scope(calls, future).await
}

/// Marks one provider call of the running turn until dropped.
#[derive(Debug)]
pub(crate) struct ProviderCallGuard(Arc<TurnProviderCalls>);

impl Drop for ProviderCallGuard {
    fn drop(&mut self) {
        // Paired with the one increment in `begin_call`.
        self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Mark the start of a provider call of the running turn. `None` when the
/// turn's surface installed no [`scope`].
#[must_use]
pub(crate) fn begin_call() -> Option<ProviderCallGuard> {
    let calls = TURN_PROVIDER_CALLS.try_with(Arc::clone).ok()?;
    *calls.last_start.lock() = Some(Instant::now());
    calls.in_flight.fetch_add(1, Ordering::AcqRel);
    calls.started.notify_waiters();
    Some(ProviderCallGuard(calls))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn begin_call_counts_only_inside_a_scope() {
        assert!(begin_call().is_none(), "a call outside a scope must not be counted");
        let calls = Arc::new(TurnProviderCalls::default());
        scope(Arc::clone(&calls), async {
            assert!(calls.waiting_since().is_none(), "no call has started yet");
            let call = begin_call().expect("test: a scope counts calls");
            assert!(calls.waiting_since().is_some(), "a running call is a provider wait");
            drop(call);
            assert!(
                calls.waiting_since().is_none(),
                "a finished call ends the provider wait"
            );
        })
        .await;
    }
}
