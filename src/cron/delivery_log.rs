//! The one info line that records what became of a scheduled result.

use sha2::{Digest as _, Sha256};

/// One delivery attempt, as logged. Every field is an opaque id, a short hash
/// or a fixed label; the result text is never part of it.
pub(crate) struct DeliveryLog<'a> {
    pub(crate) job_id: &'a str,
    /// `note`, `message` or `none`.
    pub(crate) deliver: &'static str,
    /// `bridge`, `mailbox` or `none`.
    pub(crate) route: &'static str,
    /// The channel kind and conversation or session key, logged as a short hash.
    pub(crate) target: Option<&'a str>,
    /// Why the bridge was not used for a job created over it.
    pub(crate) bridge: Option<&'static str>,
    /// `delivered`, `skipped` or `failed`.
    pub(crate) outcome: &'static str,
    pub(crate) reason: &'static str,
}

impl DeliveryLog<'_> {
    pub(crate) fn emit(&self) {
        tracing::info!(
            job_id = self.job_id,
            deliver = self.deliver,
            route = self.route,
            target = %self.target.map_or_else(|| "none".to_owned(), short_hash),
            bridge = self.bridge.unwrap_or("none"),
            outcome = self.outcome,
            reason = self.reason,
            "scheduled result delivery"
        );
    }
}

/// First 8 hex digits of the SHA-256 of `value`: enough to match log lines,
/// not to recover an id.
fn short_hash(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
