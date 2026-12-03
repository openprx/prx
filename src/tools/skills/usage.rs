//! Payload-free `skill_usage` INFO log lines for `skill_read` and `skills_manage`.
//!
//! Never logs skill instructions, resource contents, tool arguments, or file
//! paths: only bounded skill/action labels, revision ids, correlation ids from
//! write provenance, durations, and status outcomes.

use sha2::{Digest, Sha256};
use std::time::Duration;

const MAX_LABEL_BYTES: usize = 96;

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn or_dash(value: Option<&str>) -> &str {
    value.unwrap_or("-")
}

fn label(name: &str) -> String {
    if name.len() <= MAX_LABEL_BYTES {
        return name.to_owned();
    }
    let cut = name.floor_char_boundary(MAX_LABEL_BYTES);
    let digest = hex::encode(Sha256::digest(name.as_bytes()));
    let suffix = digest.get(..8).unwrap_or(digest.as_str());
    format!("{}~{suffix}", name.get(..cut).unwrap_or_default())
}

fn provenance_ids() -> (Option<String>, Option<String>) {
    let provenance = crate::memory::write_provenance::installed();
    let operation_id = provenance
        .as_ref()
        .and_then(|provenance| provenance.operation_id().map(str::to_owned));
    let run_id = provenance.as_ref().map(|provenance| provenance.run_id().to_owned());
    (operation_id, run_id)
}

/// Emit one payload-free `skill.read` log line on target `skill_usage`.
pub(super) fn log_read(
    skill: &str,
    revision_id: Option<&str>,
    has_resource: bool,
    duration: Duration,
    status: &'static str,
) {
    let (operation_id, run_id) = provenance_ids();
    let skill = label(skill);
    tracing::info!(
        target: "skill_usage",
        operation_id = or_dash(operation_id.as_deref()),
        run_id = or_dash(run_id.as_deref()),
        skill = ?skill,
        revision_id = or_dash(revision_id),
        action = "read",
        has_resource,
        duration_ms = millis(duration),
        status,
        "skill.read"
    );
}

/// Emit one payload-free `skill.manage` log line on target `skill_usage`.
pub(super) fn log_manage(skill: Option<&str>, action: &str, duration: Duration, status: &'static str) {
    let (operation_id, run_id) = provenance_ids();
    let skill = skill.map(label);
    let action = label(action);
    tracing::info!(
        target: "skill_usage",
        operation_id = or_dash(operation_id.as_deref()),
        run_id = or_dash(run_id.as_deref()),
        skill = %skill.as_ref().map_or_else(|| "-".to_owned(), |value| format!("{value:?}")),
        action = ?action,
        duration_ms = millis(duration),
        status,
        "skill.manage"
    );
}
