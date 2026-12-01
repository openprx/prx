//! How a job created from a conversation turn reaches that conversation.
//!
//! An agent job created in a conversation (a channel, Console or gateway
//! turn) is delivered back into it by default (`deliver = message`, which
//! starts an unsolicited turn on a Ramflux bridge conversation and sends a
//! mailbox message otherwise). A job that will never post there is created as
//! asked, and the tool's result tells the model so.

use crate::cron::{CronJob, JobType, ScheduledDeliver};
use crate::runtime::envelope::RuntimeSource;

/// Appended to a successful create or update result from a conversation turn
/// when a shell job will never post to that conversation.
pub(super) const SILENT_JOB_NOTE: &str = "Note: this job will not send any message to this conversation. To tell the user later, create an agent job instead.";

/// [`SILENT_JOB_NOTE`] for an agent job: it already is one, and posts once
/// its `deliver` is `message`.
pub(super) const SILENT_AGENT_JOB_NOTE: &str =
    "Note: this job will not send any message to this conversation. To tell the user later, set deliver to 'message'.";

/// Whether the call comes from a turn of a conversation a person reads: a
/// channel, Console or gateway turn the runtime vouched for, created by a
/// recorded message, outside a scheduled run, a heartbeat or a child session.
pub(super) fn from_conversation_turn(args: &serde_json::Value) -> bool {
    let trusted = args
        .get("_zc_scope_trusted")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if !trusted {
        return false;
    }
    let Some(scope) = args.get("_zc_scope").and_then(serde_json::Value::as_object) else {
        return false;
    };
    let field = |key: &str| {
        scope
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let conversation_source = field("runtime_source").is_some_and(|source| {
        source == RuntimeSource::Channel.as_str()
            || source == RuntimeSource::Console.as_str()
            || source == RuntimeSource::Gateway.as_str()
    });
    let interactive_session = field("session_key").is_some_and(|session| {
        !(session.starts_with("cron:") || session.starts_with("xin:") || session.starts_with("spawn:"))
    });
    let has_message = field("message_event_id")
        .or_else(|| field("source_message_event_id"))
        .is_some();
    conversation_source && interactive_session && has_message
}

/// Whether a run of `job` posts its result somewhere: an agent job delivered
/// as a message into its creating session, or announced to a named channel.
fn posts_result(job: &CronJob) -> bool {
    job.job_type == JobType::Agent
        && (job.deliver == ScheduledDeliver::Message || job.delivery.mode.eq_ignore_ascii_case("announce"))
}

/// The note for a job created or updated from a conversation turn that will
/// never post to that conversation, as a suffix of the tool's result.
pub(super) fn silent_job_suffix(args: &serde_json::Value, job: &CronJob) -> String {
    if from_conversation_turn(args) && !posts_result(job) {
        let note = if job.job_type == JobType::Agent {
            SILENT_AGENT_JOB_NOTE
        } else {
            SILENT_JOB_NOTE
        };
        format!("\n{note}")
    } else {
        String::new()
    }
}
