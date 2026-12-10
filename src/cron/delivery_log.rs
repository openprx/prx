//! The one info line that records what became of a scheduled result.

use super::{CronJob, JobType, ScheduledDeliver};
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

/// Logs the line for a finished run of `job` that posts its result nowhere:
/// a shell job (`reason=shell_job`), or an agent job delivered as a note or
/// not at all (`reason=delivery_none`). A `message` job logs its own line
/// when it delivers, and an `announce` delivery goes through its own path, so
/// neither is logged here.
pub(crate) fn emit_unrouted(job: &CronJob) {
    if job.delivery.mode.eq_ignore_ascii_case("announce") {
        return;
    }
    let reason = match job.job_type {
        JobType::Shell => "shell_job",
        JobType::Agent if job.deliver == ScheduledDeliver::Message => return,
        JobType::Agent => "delivery_none",
    };
    DeliveryLog {
        job_id: &job.id,
        deliver: job.deliver.as_str(),
        route: "none",
        target: None,
        bridge: None,
        outcome: "skipped",
        reason,
    }
    .emit();
}

/// Logs that the result message of job `job_id` was refused by the mailbox.
/// `error_class` is the error's payload-free class (`error_class`).
pub(crate) fn warn_message_refused(job_id: &str, error_class: &str) {
    tracing::warn!(job_id, error = error_class, "Scheduled result message refused");
}

/// Logs that the creator of job `job_id` could not be read while addressing
/// its result, so the result goes to the creating event's agent.
pub(crate) fn warn_creator_unreadable(job_id: &str, error_class: &str) {
    tracing::warn!(
        job_id,
        error = error_class,
        "Scheduled result creator unreadable; the result is addressed to the creating event's agent"
    );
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
