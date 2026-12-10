//! Goal routes: one-call creation with the whole step graph, run now, cancel,
//! the goal's steps, step add, step runs and lifecycle events.
use super::steps::{StepWrite, new_step};
use super::{
    ApiPrincipal, AppState, Subject, authorize, creation, ensure_empty_body, parse_body, required_text, respond, views,
    visible_goal,
};
use crate::{
    cron::ScheduledDeliver,
    security::policy::ResourceRiskLevel,
    xin::{
        store,
        types::{NewXinGoal, TaskKind, TaskPriority, XinWorkLink},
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GoalWrite {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    priority: Option<TaskPriority>,
    #[serde(default)]
    deliver: Option<ScheduledDeliver>,
    steps: Vec<StepWrite>,
}

/// `POST /api/xin/goals`: the goal, every step and every dependency edge in
/// one transaction; an invalid graph writes nothing.
pub(super) async fn create(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let write: GoalWrite = match parse_body(&body) {
        Ok(write) => write,
        Err(response) => return response,
    };
    let name = match required_text(&write.name, "name") {
        Ok(name) => name,
        Err(response) => return response,
    };
    if let Err(response) = authorize(&state, "gateway_api:xin:goal_create", ResourceRiskLevel::High) {
        return response;
    }
    let config = state.config.load_full();
    let creation = match creation(&state, &config, &principal, &headers) {
        Ok(creation) => creation,
        Err(response) => return response,
    };
    let mut initial_steps = Vec::with_capacity(write.steps.len());
    for step in write.steps {
        match new_step(&config, step) {
            Ok(step) => initial_steps.push(step),
            Err(response) => return response,
        }
    }
    let new = NewXinGoal {
        owner_id: Some(creation.owner_id),
        topic_id: None,
        parent_task_id: None,
        source_message_event_id: None,
        origin_link: XinWorkLink::default(),
        name,
        description: write.description,
        kind: TaskKind::User,
        priority: write.priority.unwrap_or(TaskPriority::Normal),
        deliver: write.deliver.unwrap_or_default(),
        default_provider: None,
        default_model: None,
        initial_steps,
    };
    respond(Subject::Goal, StatusCode::OK, move || {
        let goal = store::add_goal_with_creator_stamp(
            &config,
            &new,
            &creation.origin,
            creation.created_via,
            &creation.creator,
        )?;
        tracing::info!(goal_id = %goal.id, steps = goal.steps_total, "xin goal created through the gateway");
        views::goal_object(&config, &goal).map(Some)
    })
    .await
}

/// `POST /api/xin/goals/{id}/run`: clear the retry backoff of every pending
/// step so each ready one is claimed at once.
pub(super) async fn run(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = ensure_empty_body(&body) {
        return response;
    }
    if let Err(response) = authorize(&state, "gateway_api:xin:goal_run", ResourceRiskLevel::Medium) {
        return response;
    }
    let config = state.config.load_full();
    respond(Subject::Goal, StatusCode::OK, move || {
        if visible_goal(&config, &principal, &id)?.is_none() {
            return Ok(None);
        }
        let cleared = store::clear_goal_backoff(&config, &id)?;
        tracing::info!(goal_id = %id, cleared, "xin goal run requested through the gateway");
        views::goal_object(&config, &store::get_goal(&config, &id)?).map(Some)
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
    respond(Subject::Goal, StatusCode::OK, move || {
        if visible_goal(&config, &principal, &id)?.is_none() {
            return Ok(None);
        }
        let goal = store::cancel_goal(&config, &id)?;
        views::goal_object(&config, &goal).map(Some)
    })
    .await
}

pub(super) async fn steps(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
) -> Response {
    let config = state.config.load_full();
    respond(Subject::Goal, StatusCode::OK, move || {
        if visible_goal(&config, &principal, &id)?.is_none() {
            return Ok(None);
        }
        let steps = store::list_steps(&config, &id)?;
        Ok(Some(json!({ "steps": views::step_views(&steps) })))
    })
    .await
}

/// `POST /api/xin/goals/{id}/steps`: append one step; its key, dependencies
/// and the cycle check are validated in the insert transaction.
pub(super) async fn add_step(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let write: StepWrite = match parse_body(&body) {
        Ok(write) => write,
        Err(response) => return response,
    };
    if let Err(response) = authorize(&state, "gateway_api:xin:step_add", ResourceRiskLevel::High) {
        return response;
    }
    let config = state.config.load_full();
    let creation = match creation(&state, &config, &principal, &headers) {
        Ok(creation) => creation,
        Err(response) => return response,
    };
    let step = match new_step(&config, write) {
        Ok(step) => step,
        Err(response) => return response,
    };
    respond(Subject::Goal, StatusCode::OK, move || {
        if visible_goal(&config, &principal, &id)?.is_none() {
            return Ok(None);
        }
        let added = store::add_step_with_creator_stamp(&config, &id, &step, creation.created_via, &creation.creator)?;
        views::step_in_goal(&config, &added.id, &id).map(Some)
    })
    .await
}

pub(super) async fn runs(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
) -> Response {
    let config = state.config.load_full();
    respond(Subject::Goal, StatusCode::OK, move || {
        if visible_goal(&config, &principal, &id)?.is_none() {
            return Ok(None);
        }
        let runs = store::list_goal_step_runs(&config, &id)?;
        Ok(Some(
            json!({ "runs": runs.iter().map(views::step_run_view).collect::<Vec<_>>() }),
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
    respond(Subject::Goal, StatusCode::OK, move || {
        if visible_goal(&config, &principal, &id)?.is_none() {
            return Ok(None);
        }
        let events = store::list_task_events(&config, &id)?;
        Ok(Some(
            json!({ "events": events.iter().map(views::event_view).collect::<Vec<_>>() }),
        ))
    })
    .await
}
