//! HTTP/1.1 gateway surface built on `axum` and `hyper` with bounded 64 KiB
//! request payloads, protocol-compliant framing, and normalized headers.
//!
//! There is deliberately **no request timeout**. A gateway request can start an
//! agent turn, and an agent turn has no legitimate upper bound — research runs,
//! builds, and multi-hour tool chains are ordinary work here, not pathology. A
//! wall-clock cap on the outer request could only ever cut such a turn off
//! mid-flight, and it did: the former 60s `TimeoutLayer` sat *below* every inner
//! bound it was supposed to contain (single LLM call, compaction, sub-agent), so
//! it fired first and made failover and retry unreachable dead configuration.
//!
//! Work that can run long is therefore submitted as a detached job (see
//! [`jobs`]) rather than executed inside the request future, which decouples its
//! lifetime from the connection: a closed tab or a proxy hang-up no longer
//! destroys a turn halfway through its side effects. Visibility and termination
//! move to the operator instead of the clock — `prx tasks list` /
//! `prx tasks kill`, `GET /api/runtime/tasks`, and `GET /api/jobs`.

#![allow(clippy::print_stdout, clippy::print_stderr)]

mod agent_lifecycle;
mod api;
mod child_mailbox;
mod compat;
mod h2_control;
mod jobs;
mod live_frames;
mod mailbox;
#[cfg(test)]
mod platform_test_transport;
mod run_approvals;
#[cfg(test)]
mod tests;
mod turn_failure;
mod turn_readiness;
pub(crate) mod turn_source;
mod ui;
mod webhook_dedup;

include!("implementation/state.rs");
include!("implementation/server.rs");
include!("implementation/webhooks.rs");

impl AppState {
    /// Shared process-level instance awareness hub (`PRX-REQ-AWARE-01`).
    #[must_use]
    pub fn awareness(&self) -> &'static std::sync::Arc<crate::observability::awareness::AwarenessHub> {
        crate::observability::awareness::AwarenessHub::global()
    }
}
