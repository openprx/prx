//! The messages page of a spawned child session (`spawn:<run-id>`) that has
//! no conversation-session row. The child's stored turns are read through the
//! child-session store exactly as the `sessions_spawn` `history` action with
//! `transcript:true` reads them: the caller's own owner selects the records,
//! so another owner's child is not found, and the store's own exclusions
//! (erased agent scopes, inactive incarnations, deleted rows) apply.
use super::{AppState, SessionMessage};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use std::sync::Arc;

/// Prefix of a spawned child's session key.
const SPAWN_SESSION_PREFIX: &str = "spawn:";

/// The messages page of the spawned child `session_id` owned by `owner_id`,
/// or `None` when `session_id` is not a spawned child's key (the route then
/// answers as before). A child of another owner and a child that does not
/// exist get the same `404 {"error":"Session not found"}` the route gives any
/// unknown session.
pub(super) async fn child_messages(
    state: &AppState,
    session_id: &str,
    owner_id: &str,
    limit: usize,
    offset: usize,
) -> Option<Response> {
    if !session_id.starts_with(SPAWN_SESSION_PREFIX) {
        return None;
    }
    let memory = Arc::clone(&state.mem);
    let workspace = state
        .config
        .pin()
        .effective
        .workspace_dir
        .to_string_lossy()
        .into_owned();
    let owner = owner_id.to_owned();
    let key = session_id.to_owned();
    let read =
        crate::runtime::blocking::spawn_blocking(move || stored_child_turns(memory.as_ref(), &workspace, &owner, &key))
            .await;
    Some(match read {
        Ok(Ok(Some(turns))) => Json(page(turns, limit, offset)).into_response(),
        Ok(Ok(None)) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "Session not found" })),
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!(
                error = %crate::agent::diagnostics::error_class(&error),
                "Failed to load child session turns"
            );
            load_failed()
        }
        Err(_) => {
            tracing::error!("child session turn read did not complete");
            load_failed()
        }
    })
}

/// The stored turns of the owner's child session `key`, oldest first; `None`
/// when the owner holds no such child or the backend keeps no child sessions.
fn stored_child_turns(
    memory: &dyn crate::memory::Memory,
    workspace: &str,
    owner: &str,
    key: &str,
) -> anyhow::Result<Option<Vec<crate::memory::child_sessions::ChildTurn>>> {
    let Some(store) = memory.child_session_store() else {
        return Ok(None);
    };
    let Some(record) = store
        .sessions(workspace, owner)?
        .into_iter()
        .find(|record| record.session_key == key)
    else {
        return Ok(None);
    };
    store.history(&record).map(Some)
}

/// The Console page shape over the child's turns: the newest `limit` turns
/// after skipping the newest `offset`, in chronological order. Content is the
/// redacted form, as the transcript action shows it.
fn page(turns: Vec<crate::memory::child_sessions::ChildTurn>, limit: usize, offset: usize) -> Vec<SessionMessage> {
    let mut page: Vec<SessionMessage> = turns
        .into_iter()
        .rev()
        .skip(offset)
        .take(limit)
        .map(|turn| SessionMessage {
            role: turn.role,
            content: crate::security::redaction::redact_secrets(&turn.content),
            timestamp: turn.timestamp.to_rfc3339(),
            message_id: turn.event_id,
            agent: None,
        })
        .collect();
    page.reverse();
    page
}

fn load_failed() -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": "Failed to load session messages" })),
    )
        .into_response()
}
