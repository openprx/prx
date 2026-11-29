//! Step routes: the step item of a create or step-add body, and read, retry,
//! skip and remove of one step. A step is visible through its goal; a step of
//! another owner's goal answers `404 xin_step_unknown`.
use super::{
    ApiPrincipal, AppState, Subject, authorize, ensure_empty_body, field_invalid, optional_text, required_text,
    respond, shell_grant, views, visible_step,
};
use crate::{
    config::Config,
    security::policy::ResourceRiskLevel,
    xin::{
        store,
        types::{ExecutionMode, NewXinStep},
    },
};
use axum::{
    Extension,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// One step of a goal create body, or the body of a step add. Without
/// `depends_on` the step depends on the step created just before it;
/// `depends_on: []` means it depends on nothing.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StepWrite {
    #[serde(default)]
    key: Option<String>,
    name: String,
    #[serde(default)]
    description: Option<String>,
    payload: String,
    #[serde(default)]
    execution_mode: Option<ExecutionMode>,
    #[serde(default)]
    lease_ttl_secs: Option<u64>,
    #[serde(default)]
    depends_on: Option<Vec<String>>,
    #[serde(default)]
    max_attempts: Option<u32>,
    #[serde(default)]
    retry_backoff_secs: Option<u64>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

/// The store input of a step item. Keys and dependencies are validated by
/// the store, inside the insert transaction.
#[expect(
    clippy::result_large_err,
    reason = "the axum `Response` is the error contract of the Xin job handlers"
)]
pub(super) fn new_step(config: &Config, write: StepWrite) -> Result<NewXinStep, Response> {
    let name = required_text(&write.name, "name")?;
    let payload = required_text(&write.payload, "payload")?;
    if write.max_attempts == Some(0) {
        return Err(field_invalid("max_attempts must be at least 1"));
    }
    let execution_mode = write.execution_mode.unwrap_or(ExecutionMode::AgentSession);
    let approval_grant_json = shell_grant(config, &execution_mode, &payload)?;
    Ok(NewXinStep {
        key: write.key,
        depends_on: write.depends_on,
        name,
        description: write.description,
        execution_mode,
        payload,
        max_attempts: write.max_attempts,
        retry_backoff_secs: write.retry_backoff_secs,
        provider: optional_text(write.provider.as_deref(), "provider")?,
        model: optional_text(write.model.as_deref(), "model")?,
        approval_grant_json,
        lease_ttl_secs: write.lease_ttl_secs.unwrap_or(0),
    })
}

pub(super) async fn get(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
) -> Response {
    let config = state.config.load_full();
    respond(Subject::Step, StatusCode::OK, move || {
        visible_step(&config, &principal, &id)?
            .map(|(step, goal)| views::step_in_goal(&config, &step.id, &goal.id))
            .transpose()
    })
    .await
}

pub(super) async fn retry(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = ensure_empty_body(&body) {
        return response;
    }
    if let Err(response) = authorize(&state, "gateway_api:xin:step_retry", ResourceRiskLevel::Medium) {
        return response;
    }
    let config = state.config.load_full();
    respond(Subject::Step, StatusCode::OK, move || {
        let Some((_, goal)) = visible_step(&config, &principal, &id)? else {
            return Ok(None);
        };
        let retried = store::retry_step(&config, &id)?;
        let mut view = views::step_in_goal(&config, &retried.step.id, &goal.id)?;
        if let Some(object) = view.as_object_mut() {
            object.insert("reset".to_owned(), json!(retried.reset));
        }
        Ok(Some(view))
    })
    .await
}

pub(super) async fn skip(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = ensure_empty_body(&body) {
        return response;
    }
    if let Err(response) = authorize(&state, "gateway_api:xin:step_skip", ResourceRiskLevel::Medium) {
        return response;
    }
    let config = state.config.load_full();
    respond(Subject::Step, StatusCode::OK, move || {
        let Some((_, goal)) = visible_step(&config, &principal, &id)? else {
            return Ok(None);
        };
        let skipped = store::skip_step(&config, &id)?;
        views::step_in_goal(&config, &skipped.id, &goal.id).map(Some)
    })
    .await
}

pub(super) async fn remove(
    State(state): State<AppState>,
    Extension(principal): Extension<ApiPrincipal>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(response) = ensure_empty_body(&body) {
        return response;
    }
    if let Err(response) = authorize(&state, "gateway_api:xin:step_remove", ResourceRiskLevel::Medium) {
        return response;
    }
    let config = state.config.load_full();
    respond(
        Subject::Step,
        StatusCode::OK,
        move || -> anyhow::Result<Option<Value>> {
            if visible_step(&config, &principal, &id)?.is_none() {
                return Ok(None);
            }
            store::remove_step(&config, &id)?;
            Ok(Some(json!({ "id": id, "removed": true })))
        },
    )
    .await
}
