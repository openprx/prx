//! Task routes: creation, run now, cancel, runs and lifecycle events.
use super::{
    ApiPrincipal, AppState, Subject, TaskBusy, authorize, creation, ensure_empty_body, field_invalid, parse_body,
    required_text, respond, shell_grant, views, visible_task,
};
use crate::{
    cron::{ScheduledContext, ScheduledDeliver},
    security::policy::ResourceRiskLevel,
    xin::{
        store,
        types::{ExecutionMode, NewXinTask, TaskKind, TaskPriority, XinWorkLink},
    },
};
use axum::{
    Extension,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use serde::Deserialize;
use serde_json::json;

/// Run rows a task keeps (the store's retention), all of which a runs list
/// returns.
const TASK_RUNS_RETAINED: usize = 50;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskWrite {
    name: String,
    payload: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    execution_mode: Option<ExecutionMode>,
    #[serde(default)]
    priority: Option<TaskPriority>,
    #[serde(default)]
    recurring: Option<bool>,
    #[serde(default)]
    interval_secs: Option<u64>,
    #[serde(default)]
    context: Option<ScheduledContext>,
    #[serde(default)]
    deliver: Option<ScheduledDeliver>,
}

/// `POST /api/xin/tasks`. A recurring task needs `interval_secs >= 1`
/// (0 means "no interval"); there is no floor beyond that.
pub(super) async fn create(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let write: TaskWrite = match parse_body(&body) {
        Ok(write) => write,
        Err(response) => return response,
    };
    let (name, payload) = match (
        required_text(&write.name, "name"),
        required_text(&write.payload, "payload"),
    ) {
        (Ok(name), Ok(payload)) => (name, payload),
        (Err(response), _) | (_, Err(response)) => return response,
    };
    let recurring = write.recurring.unwrap_or(false);
    let interval_secs = write.interval_secs.unwrap_or(0);
    if recurring && interval_secs == 0 {
        return field_invalid("a recurring task needs interval_secs >= 1");
    }
    if let Err(response) = authorize(&state, "gateway_api:xin:create", ResourceRiskLevel::High) {
        return response;
    }
    let config = state.config.load_full();
    let creation = match creation(&state, &config, &principal, &headers) {
        Ok(creation) => creation,
        Err(response) => return response,
    };
    let execution_mode = write.execution_mode.unwrap_or(ExecutionMode::AgentSession);
    let approval_grant_json = match shell_grant(&config, &execution_mode, &payload) {
        Ok(grant) => grant,
        Err(response) => return response,
    };
    let new = NewXinTask {
        owner_id: Some(creation.owner_id),
        topic_id: None,
        parent_task_id: None,
        source_message_event_id: None,
        name,
        description: write.description,
        kind: TaskKind::User,
        priority: write.priority.unwrap_or(TaskPriority::Normal),
        execution_mode,
        payload,
        recurring,
        interval_secs,
        approval_grant_json,
    };
    let context = write.context.unwrap_or_default();
    let deliver = write.deliver.unwrap_or_default();
    respond(Subject::Task, StatusCode::OK, move || {
        let task = store::add_task_with_stored_options(
            &config,
            &new,
            &creation.origin,
            creation.created_via,
            &creation.creator,
            context,
            deliver,
            &XinWorkLink::default(),
        )?;
        tracing::info!(task_id = %task.id, "xin task created through the gateway");
        views::task_view(&config, &task).map(Some)
    })
    .await
}

/// `POST /api/xin/tasks/{id}/run`: claim the task as a manual run before
/// answering, then run it in the background. `202` names the claimed run;
/// a task that is running or cancelled, or that no claim reached, is
/// `409 xin_task_busy`.
pub(super) async fn run(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = ensure_empty_body(&body) {
        return response;
    }
    if let Err(response) = authorize(&state, "gateway_api:xin:run", ResourceRiskLevel::High) {
        return response;
    }
    let config = state.config.load_full();
    respond(Subject::Task, StatusCode::ACCEPTED, move || {
        if visible_task(&config, &principal, &id)?.is_none() {
            return Ok(None);
        }
        let security = crate::runtime::bootstrap::build_security_policy(&config);
        let Some(epoch) = crate::xin::runner::start_task_run((*config).clone(), security, &id)? else {
            return Err(TaskBusy.into());
        };
        tracing::info!(task_id = %id, epoch, "xin task run started through the gateway");
        Ok(Some(
            json!({ "id": id, "run_id": format!("xin:{id}:{epoch}"), "status": "running" }),
        ))
    })
    .await
}

pub(super) async fn cancel(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = ensure_empty_body(&body) {
        return response;
    }
    if let Err(response) = authorize(&state, "gateway_api:xin:cancel", ResourceRiskLevel::Medium) {
        return response;
    }
    let config = state.config.load_full();
    respond(Subject::Task, StatusCode::OK, move || {
        if visible_task(&config, &principal, &id)?.is_none() {
            return Ok(None);
        }
        let task = store::cancel_task(&config, &id)?;
        views::task_view(&config, &task).map(Some)
    })
    .await
}

pub(super) async fn runs(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
) -> Response {
    let config = state.config.load_full();
    respond(Subject::Task, StatusCode::OK, move || {
        if visible_task(&config, &principal, &id)?.is_none() {
            return Ok(None);
        }
        let runs = store::list_runs(&config, &id, TASK_RUNS_RETAINED)?;
        Ok(Some(
            json!({ "runs": runs.iter().map(views::task_run_view).collect::<Vec<_>>() }),
        ))
    })
    .await
}

pub(super) async fn events(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
) -> Response {
    let config = state.config.load_full();
    respond(Subject::Task, StatusCode::OK, move || {
        if visible_task(&config, &principal, &id)?.is_none() {
            return Ok(None);
        }
        let events = store::list_task_events(&config, &id)?;
        Ok(Some(
            json!({ "events": events.iter().map(views::event_view).collect::<Vec<_>>() }),
        ))
    })
    .await
}
