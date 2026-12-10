//! Durable readback of one rf run (`run_readback_v1`):
//! `GET /api/sessions/{session_id}/runs/{run_id}`.
//!
//! The answer comes from the run's attempt row and its durable terminal,
//! approval and history rows only, read in one statement
//! ([`crate::memory::Memory::rf_run_readback`]); the in-memory job store is
//! never consulted, so the answer is the same after the job record is gone
//! and after a daemon restart. Authentication is the rf contract guard's
//! bearer check plus the paired-owner rule of the neighbouring run routes
//! (`rf_replay::post_run_cancel`). The attempt row is looked up by the
//! caller's owner id, the session id and the run id together, so a run of
//! another session, a session of another owner and an unknown run all answer
//! the same `404 run_unknown`. A run whose message or reply was deleted
//! answers `deleted: true` with `reply: null`: the store serves no reply text
//! once either delete mark is set or the reply's history row is a tombstone.

use super::super::ApiPrincipal;
use super::super::capabilities::{coded_error, rf_session_refusal};
use crate::gateway::AppState;
use axum::{
    Json,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;

/// The readback body. Every nullable field is emitted as `null`, never
/// omitted. `attachments` and `input_attachments` stay empty until the
/// attachment feature fills them.
#[derive(Serialize)]
struct RunReadback<'a> {
    run_id: &'a str,
    /// Every run this route finds has an attempt row, whose key includes the
    /// `client_message_id`, so it is never `null` here.
    client_message_id: String,
    agent: String,
    attempt: i64,
    status: &'static str,
    code: Option<&'static str>,
    reply: Option<String>,
    attachments: &'static [serde_json::Value],
    input_attachments: &'static [serde_json::Value],
    deleted: bool,
}

fn run_unknown() -> Response {
    coded_error(
        StatusCode::NOT_FOUND,
        "run_unknown",
        "this owner has no run with this id in this session",
    )
}

fn workspace_of(state: &AppState) -> String {
    state
        .config
        .pin()
        .effective
        .workspace_dir
        .to_string_lossy()
        .into_owned()
}

/// `GET /api/sessions/{session_id}/runs/{run_id}`: `200` with the run's
/// durable state; no such run of this owner in this session is
/// `404 run_unknown`. Behind the rf contract guard.
pub(in crate::gateway::api) async fn get_run(
    State(state): State<AppState>,
    Path((session_id, run_id)): Path<(String, String)>,
    request: Request,
) -> Response {
    let owner_authenticated = super::super::owner_authenticated(&state, request.headers());
    if let Some(refusal) = rf_session_refusal(request.uri().query(), owner_authenticated, false) {
        return refusal;
    }
    let Some(principal) = request.extensions().get::<ApiPrincipal>() else {
        return coded_error(
            StatusCode::UNAUTHORIZED,
            "auth_failed",
            "a valid bearer token is required",
        );
    };
    let workspace = workspace_of(&state);
    let readback = match state
        .mem
        .rf_run_readback(&workspace, &principal.owner_id, &session_id, &run_id)
        .await
    {
        Ok(Some(readback)) => readback,
        Ok(None) => return run_unknown(),
        Err(error) => {
            tracing::warn!(error_kind = super::console_error_kind(&error), "rf run readback failed");
            return coded_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage_unavailable",
                "the run record could not be read",
            );
        }
    };
    let (status, code) = match readback.terminal {
        Some(terminal) => (terminal.status(), terminal.code()),
        None if readback.awaiting_approval => ("awaiting_approval", None),
        None => ("running", None),
    };
    Json(RunReadback {
        run_id: &run_id,
        client_message_id: readback.client_message_id,
        agent: readback.agent_key,
        attempt: readback.attempt,
        status,
        code,
        reply: readback.reply,
        attachments: &[],
        input_attachments: &[],
        deleted: readback.deleted,
    })
    .into_response()
}
