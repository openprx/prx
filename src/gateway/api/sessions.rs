mod ag_ui;
mod ag_ui_events;
pub(super) use ag_ui::post_ag_ui_run;
mod mailbox;
pub(in crate::gateway) use mailbox::recover_startup;
mod rf_delete;
pub(in crate::gateway) use rf_delete::settle_pending_at_startup;
mod rf_message;
mod rf_replay;
mod rf_run_readback;
pub(super) use rf_run_readback::get_run;
mod spawn_history;
mod target;
mod trace;
pub(in crate::gateway) use trace::ConsoleTraceHub;
pub(super) use trace::{get_session_traces, stream_session_events};

include!("sessions/handlers.rs");
include!("sessions/message_submission.rs");
include!("sessions/inline_tests.rs");

pub(super) async fn post_message_delete_aware(
    State(state): State<AppState>,
    Path((session_id, client_message_id)): Path<(String, String)>,
    request: Request,
) -> Response {
    let response = post_message_delete(
        State(state),
        Path((session_id.clone(), client_message_id.clone())),
        request,
    )
    .await;
    if response.status().is_success() {
        crate::observability::awareness::AwarenessHub::global().purge_erased(&[
            crate::observability::awareness::ErasureTag::Message(client_message_id.into()),
            crate::observability::awareness::ErasureTag::Session(session_id.into()),
        ]);
    }
    response
}

pub(super) async fn post_batch_delete_aware(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    request: Request,
) -> Response {
    let response = post_batch_delete(State(state), Path(session_id.clone()), request).await;
    if response.status().is_success() {
        crate::observability::awareness::AwarenessHub::global()
            .purge_erased(&[crate::observability::awareness::ErasureTag::Session(session_id.into())]);
    }
    response
}

pub(super) async fn post_reply_delete_aware(
    State(state): State<AppState>,
    Path((session_id, run_id)): Path<(String, String)>,
    request: Request,
) -> Response {
    let response = post_reply_delete(State(state), Path((session_id.clone(), run_id.clone())), request).await;
    if response.status().is_success() {
        crate::observability::awareness::AwarenessHub::global().purge_erased(&[
            crate::observability::awareness::ErasureTag::Run(run_id.into()),
            crate::observability::awareness::ErasureTag::Session(session_id.into()),
        ]);
    }
    response
}
