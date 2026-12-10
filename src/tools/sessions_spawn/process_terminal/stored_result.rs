//! The run's own stored result row, read first when recovery finds no signed
//! completion journal.
//!
//! The row is trusted only when its `result_seal` verifies under the run key of
//! the verified launch. That protects against writers of the shared store that
//! cannot read the transport secret; any process of the same OS user that can
//! read the secret can derive the run key and seal a row itself.
use crate::memory::MemoryFabric;
use anyhow::Context;

/// What a finished process child recorded under its single result key.
pub(in crate::tools::sessions_spawn) struct StoredWorkerResult {
    pub(in crate::tools::sessions_spawn) success: bool,
    /// The run ended because its work was cancelled (a requested stop or the
    /// worker's own cancelled result), not because it failed.
    pub(in crate::tools::sessions_spawn) cancelled: bool,
    /// The reply on success, the failure text otherwise (already redacted).
    pub(in crate::tools::sessions_spawn) content: String,
    pub(in crate::tools::sessions_spawn) finished_at: chrono::DateTime<chrono::Utc>,
}

/// Read `worker:<run>:result`. `None` when no row exists, when the row is an
/// owner-loss terminal of an older binary, which records that no result was
/// written, or when its seal is missing, malformed or does not verify under
/// `seal_key`.
pub(super) async fn read(
    fabric: &MemoryFabric,
    owner: &str,
    run: &str,
    seal_key: &crate::security::runtime_key::DecisionKey,
) -> anyhow::Result<Option<StoredWorkerResult>> {
    let key = crate::session_worker::protocol::worker_result_key(run);
    let Some(event) = fabric
        .memory()
        .find_owned_message_event_by_idempotency_key(fabric.workspace_id(), owner, &key)
        .await?
    else {
        return Ok(None);
    };
    anyhow::ensure!(
        event.id > 0
            && event.workspace_id == fabric.workspace_id()
            && event.owner_id.as_deref() == Some(owner)
            && event.run_id.as_deref() == Some(run)
            && event.role == "event"
            && event.event_type == "worker.result.created"
            && event.idempotency_key.as_deref() == Some(key.as_str()),
        "stored worker result differs from its run"
    );
    let payload: serde_json::Value = serde_json::from_str(
        event
            .raw_payload_json
            .as_deref()
            .context("stored worker result payload missing")?,
    )?;
    if payload.get("unconfirmed").and_then(serde_json::Value::as_bool) == Some(true) {
        return Ok(None);
    }
    // An unsealed row (written before the seal existed, or by a writer without
    // the run key) reads as unconfirmed, as if no row existed. Not a warning:
    // the restart sweep repeats.
    if !crate::session_worker::protocol::worker_result_payload_sealed(seal_key, owner, run, &event.content, &payload) {
        tracing::debug!(
            run_id = %crate::agent::diagnostics::text_class(run),
            "stored worker result is not sealed for its run"
        );
        return Ok(None);
    }
    let success = payload
        .get("success")
        .and_then(serde_json::Value::as_bool)
        .context("stored worker result success flag missing")?;
    let cancelled = payload.get("cancelled").and_then(serde_json::Value::as_bool) == Some(true);
    let content = if success {
        event.content
    } else {
        payload
            .get("error")
            .and_then(serde_json::Value::as_str)
            .map_or(event.content, str::to_owned)
    };
    let finished_at = chrono::DateTime::parse_from_rfc3339(&event.created_at)?.with_timezone(&chrono::Utc);
    Ok(Some(StoredWorkerResult {
        success,
        cancelled,
        content,
        finished_at,
    }))
}
