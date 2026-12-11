//! Owner-bearer Xin routes: inventory, creation and control of tasks, goals
//! and the steps of a goal's dependency graph.
//!
//! Every route sits behind [`super::capabilities::guard`] and acts for its
//! [`ApiPrincipal`]. A row stored under the principal's owner id is the
//! principal's; a row with no owner whose origin is the local operator (the
//! `prx xin` CLI) belongs to the install owner, so a paired bearer sees and
//! manages it and a request with pairing off does not (the cron rule). A step
//! is visible through its goal. Every mutation goes through
//! [`super::authorize_operator_mutation`]; a stored shell payload is also
//! checked against the command policy with the operator's grant for exactly
//! that command. No route adds a count limit, budget or confirmation.
use super::{ApiPrincipal, AppState, capabilities::coded_error};
use crate::{
    config::Config,
    cron::{JobCreator, agent_jobs::Kind},
    security::agent_level::CreatorStamp,
    security::policy::{ApprovalGrant, PERSISTED_APPROVAL_GRANT_TTL_SECS, ResourceRiskLevel},
    tools::execution::JobOrigin,
    xin::{
        store,
        types::{ExecutionMode, XinGoal, XinStep, XinTask},
    },
};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

mod goals;
mod steps;
mod tasks;
mod views;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    agent: Option<String>,
}

/// What a route addresses, for its `404` code.
#[derive(Clone, Copy)]
enum Subject {
    Task,
    Goal,
    Step,
}

impl Subject {
    const fn of(kind: Kind) -> Self {
        if matches!(kind, Kind::XinGoal) {
            Self::Goal
        } else {
            Self::Task
        }
    }
}

fn unknown(subject: Subject) -> Response {
    let (code, message) = match subject {
        Subject::Task => ("xin_task_unknown", "no such Xin job"),
        Subject::Goal => ("xin_goal_unknown", "no such Xin job"),
        Subject::Step => ("xin_step_unknown", "no such Xin step"),
    };
    coded_error(StatusCode::NOT_FOUND, code, message)
}

fn unavailable() -> Response {
    coded_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "storage_unavailable",
        "Xin jobs are unavailable",
    )
}

fn field_invalid(message: &str) -> Response {
    coded_error(StatusCode::BAD_REQUEST, "field_invalid", message)
}

/// A task run that claimed nothing: the task is running or cancelled, or
/// another claim won.
#[derive(Debug, thiserror::Error)]
#[error("xin_task_busy")]
struct TaskBusy;

/// The response for a failed store call. A rejected step graph answers `400`
/// with the store's message unchanged and its leading code; an unknown row
/// answers the `404` of the row it names, or of `subject`.
fn failure(error: &anyhow::Error, subject: Subject) -> Response {
    if error.downcast_ref::<TaskBusy>().is_some() {
        return coded_error(
            StatusCode::CONFLICT,
            "xin_task_busy",
            "the Xin task is running or cancelled",
        );
    }
    if let Some(graph) = error.downcast_ref::<store::StepGraphError>() {
        let message = graph.to_string();
        let code = message.split_once(':').map_or(message.as_str(), |(code, _)| code);
        return coded_error(StatusCode::BAD_REQUEST, code, &message);
    }
    if let Some(lookup) = error.downcast_ref::<store::JobLookupError>() {
        return unknown(match lookup {
            store::JobLookupError::Task(_) => Subject::Task,
            store::JobLookupError::Goal(_) => Subject::Goal,
            store::JobLookupError::Step(_) => Subject::Step,
        });
    }
    if error
        .downcast_ref::<rusqlite::Error>()
        .is_some_and(|error| matches!(error, rusqlite::Error::QueryReturnedNoRows))
    {
        return unknown(subject);
    }
    tracing::warn!(
        error = %crate::agent::diagnostics::error_class(error),
        "xin store call failed"
    );
    unavailable()
}

/// Run a store call off the async runtime. `Ok(None)` is the `404` of
/// `subject`; `Ok(Some(value))` answers `status` with `value`.
async fn respond(
    subject: Subject,
    status: StatusCode,
    call: impl FnOnce() -> anyhow::Result<Option<Value>> + Send + 'static,
) -> Response {
    match crate::runtime::blocking::spawn_blocking(call).await {
        Ok(Ok(Some(value))) => (status, Json(value)).into_response(),
        Ok(Ok(None)) => unknown(subject),
        Ok(Err(error)) => failure(&error, subject),
        Err(_) => unavailable(),
    }
}

/// Whether `principal` may see and manage the row `id` stored with
/// `owner_id` and `origin`. A paired bearer is the install owner: rows the
/// local operator created carry no owner id and are its, and so is work any
/// named agent created, whichever conversation owns it (a bridge conversation
/// stores it under its sender). With pairing off only rows stored under
/// `api:local` are visible.
fn owns(
    config: &Config,
    id: &str,
    kind: Kind,
    owner_id: Option<&str>,
    origin: &JobOrigin,
    principal: &ApiPrincipal,
) -> anyhow::Result<bool> {
    if owner_id == Some(principal.owner_id.as_str()) {
        return Ok(true);
    }
    if principal.is_local() {
        return Ok(false);
    }
    if owner_id.is_none() && *origin == JobOrigin::LocalOperator {
        return Ok(true);
    }
    let (creator, _) = crate::cron::agent_jobs::metadata(config, id, kind)?;
    Ok(crate::cron::agent_jobs::creator_name(&creator).is_some())
}

fn visible_task(config: &Config, principal: &ApiPrincipal, id: &str) -> anyhow::Result<Option<XinTask>> {
    let task = store::get_task(config, id)?;
    Ok(owns(
        config,
        &task.id,
        Kind::XinTask,
        task.owner_id.as_deref(),
        &task.origin,
        principal,
    )?
    .then_some(task))
}

fn visible_goal(config: &Config, principal: &ApiPrincipal, id: &str) -> anyhow::Result<Option<XinGoal>> {
    let goal = store::get_goal(config, id)?;
    Ok(owns(
        config,
        &goal.id,
        Kind::XinGoal,
        goal.owner_id.as_deref(),
        &goal.origin,
        principal,
    )?
    .then_some(goal))
}

/// A step and its goal, when the principal owns the goal.
fn visible_step(config: &Config, principal: &ApiPrincipal, id: &str) -> anyhow::Result<Option<(XinStep, XinGoal)>> {
    let step = store::get_step(config, id)?;
    let goal = store::get_goal(config, &step.goal_id)?;
    Ok(owns(
        config,
        &goal.id,
        Kind::XinGoal,
        goal.owner_id.as_deref(),
        &goal.origin,
        principal,
    )?
    .then_some((step, goal)))
}

/// A body that is absent or `{}`.
#[expect(
    clippy::result_large_err,
    reason = "the axum `Response` is the error contract of the Xin job handlers"
)]
fn ensure_empty_body(body: &Bytes) -> Result<(), Response> {
    if body.is_empty()
        || serde_json::from_slice::<Value>(body).is_ok_and(|v| v.as_object().is_some_and(|o| o.is_empty()))
    {
        Ok(())
    } else {
        Err(field_invalid("request body must be empty"))
    }
}

/// A JSON body of type `T`; unknown fields are refused.
#[expect(
    clippy::result_large_err,
    reason = "the axum `Response` is the error contract of the Xin job handlers"
)]
fn parse_body<T: for<'de> Deserialize<'de>>(body: &Bytes) -> Result<T, Response> {
    if body.is_empty() {
        return Err(field_invalid("request body is required"));
    }
    serde_json::from_slice(body).map_err(|error| field_invalid(&format!("malformed request: {error}")))
}

#[expect(
    clippy::result_large_err,
    reason = "the axum `Response` is the error contract of the Xin job handlers"
)]
fn authorize(state: &AppState, operation: &str, risk: ResourceRiskLevel) -> Result<(), Response> {
    super::authorize_operator_mutation(state, operation, risk).map_err(IntoResponse::into_response)
}

/// Who a create or step-add through these routes records, from a
/// server-built trusted scope whose owner is the principal (as cron's
/// routes do): the owner, the origin, the creating surface and the stamp.
struct Creation {
    owner_id: String,
    origin: JobOrigin,
    created_via: JobCreator,
    creator: CreatorStamp,
}

#[expect(
    clippy::result_large_err,
    reason = "the axum `Response` is the error contract of the Xin job handlers"
)]
fn creation(
    state: &AppState,
    config: &Config,
    principal: &ApiPrincipal,
    headers: &HeaderMap,
) -> Result<Creation, Response> {
    let lineage = crate::cron::lineage_from_trusted_scope(
        config,
        &json!({
            "_prx_scope_vouched": true,
            "_prx_scope": { "owner_id": principal.owner_id, "owner_isolated": true },
        }),
    );
    let owner_id = lineage
        .owner_id
        .map(|owner| owner.trim().to_owned())
        .filter(|owner| !owner.is_empty())
        .ok_or_else(|| {
            (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "xin owner cannot be derived for this API token" })),
            )
                .into_response()
        })?;
    // A paired bearer writes as the operator, so its runs keep Main's live
    // level; a request accepted with pairing off gains nothing.
    let created_via = if super::owner_authenticated(state, headers) {
        JobCreator::OperatorCli
    } else {
        JobCreator::AgentTool
    };
    Ok(Creation {
        owner_id,
        origin: lineage.origin,
        created_via,
        creator: lineage.creator,
    })
}

/// The stored grant of a shell payload, after the command policy accepted it
/// at the HTTP boundary (as cron's routes do). The operator's request carries
/// the grant an approval would mint for exactly this command, so only an
/// operator-configured `read_only` level, allowlist or forbidden path refuses
/// it. Other modes store no grant.
#[expect(
    clippy::result_large_err,
    reason = "the axum `Response` is the error contract of the Xin job handlers"
)]
fn shell_grant(config: &Config, mode: &ExecutionMode, payload: &str) -> Result<Option<String>, Response> {
    if *mode != ExecutionMode::Shell {
        return Ok(None);
    }
    let policy = crate::runtime::bootstrap::build_security_policy(config);
    let grant = ApprovalGrant::for_command("xin", payload, "gateway_operator", None);
    crate::security::SideEffectGate::new(policy.as_ref())
        .authorize_command_execution_at_level(config.autonomy.level, None, "xin", payload, Some(&grant))
        .map_err(|error| (StatusCode::FORBIDDEN, Json(json!({ "error": error }))).into_response())?;
    let stored = ApprovalGrant::persisted_for_command(
        "xin_runner",
        payload,
        "gateway_operator",
        None,
        PERSISTED_APPROVAL_GRANT_TTL_SECS,
    );
    serde_json::to_string(&stored).map(Some).map_err(|_| unavailable())
}

/// A text field that must not be blank, trimmed.
#[expect(
    clippy::result_large_err,
    reason = "the axum `Response` is the error contract of the Xin job handlers"
)]
fn required_text(value: &str, field: &str) -> Result<String, Response> {
    let value = value.trim();
    if value.is_empty() {
        Err(field_invalid(&format!("{field} must not be blank")))
    } else {
        Ok(value.to_owned())
    }
}

/// An optional text field: absent stays absent, present must not be blank.
#[expect(
    clippy::result_large_err,
    reason = "the axum `Response` is the error contract of the Xin job handlers"
)]
fn optional_text(value: Option<&str>, field: &str) -> Result<Option<String>, Response> {
    value.map(|value| required_text(value, field)).transpose()
}

fn visible(config: &Config, principal: &ApiPrincipal, kind: Kind, id: &str) -> anyhow::Result<Option<Value>> {
    match kind {
        Kind::XinTask => visible_task(config, principal, id)?
            .map(|task| views::task_view(config, &task))
            .transpose(),
        Kind::XinGoal => visible_goal(config, principal, id)?
            .map(|goal| views::goal_view(config, &goal))
            .transpose(),
        Kind::Cron => anyhow::bail!("invalid Xin kind"),
    }
}

async fn list(state: AppState, principal: ApiPrincipal, filter: Filter, kind: Kind) -> Response {
    if filter
        .agent
        .as_deref()
        .is_some_and(|name| crate::config::agent_name::AgentName::parse(name).is_err())
    {
        return field_invalid("agent must be a valid name");
    }
    let config = state.config.load_full();
    respond(Subject::of(kind), StatusCode::OK, move || {
        let mut jobs = Vec::new();
        match kind {
            Kind::XinTask => {
                for task in store::list_tasks(&config)? {
                    if owns(
                        &config,
                        &task.id,
                        kind,
                        task.owner_id.as_deref(),
                        &task.origin,
                        &principal,
                    )? {
                        jobs.push(views::task_view(&config, &task)?);
                    }
                }
            }
            Kind::XinGoal => {
                for goal in store::list_goals(&config)? {
                    if owns(
                        &config,
                        &goal.id,
                        kind,
                        goal.owner_id.as_deref(),
                        &goal.origin,
                        &principal,
                    )? {
                        jobs.push(views::goal_view(&config, &goal)?);
                    }
                }
            }
            Kind::Cron => anyhow::bail!("invalid Xin kind"),
        }
        jobs.retain(|job| {
            filter
                .agent
                .as_deref()
                .is_none_or(|name| job.get("creator_agent").and_then(Value::as_str) == Some(name))
        });
        Ok(Some(if matches!(kind, Kind::XinGoal) {
            json!({"goals":jobs})
        } else {
            json!({"tasks":jobs})
        }))
    })
    .await
}

async fn item(state: AppState, principal: ApiPrincipal, id: String, kind: Kind) -> Response {
    let config = state.config.load_full();
    respond(Subject::of(kind), StatusCode::OK, move || {
        visible(&config, &principal, kind, &id)
    })
    .await
}

#[derive(Clone, Copy)]
enum Control {
    Pause,
    Resume,
    Remove,
}

async fn control(
    state: AppState,
    principal: ApiPrincipal,
    id: String,
    kind: Kind,
    operation: Control,
    body: Bytes,
) -> Response {
    if let Err(response) = ensure_empty_body(&body) {
        return response;
    }
    if let Err(response) = authorize(
        &state,
        match operation {
            Control::Pause => "gateway_api:xin:pause",
            Control::Resume => "gateway_api:xin:resume",
            Control::Remove => "gateway_api:xin:remove",
        },
        ResourceRiskLevel::Medium,
    ) {
        return response;
    }
    let config = state.config.load_full();
    respond(Subject::of(kind), StatusCode::OK, move || {
        if visible(&config, &principal, kind, &id)?.is_none() {
            return Ok(None);
        }
        match (kind, operation) {
            (Kind::XinTask, Control::Pause) => {
                store::pause_task(&config, &id)?;
            }
            (Kind::XinTask, Control::Resume) => {
                store::resume_task(&config, &id)?;
            }
            (Kind::XinTask, Control::Remove) => store::remove_task(&config, &id)?,
            (Kind::XinGoal, Control::Pause) => {
                store::pause_goal(&config, &id)?;
            }
            (Kind::XinGoal, Control::Resume) => {
                store::resume_goal(&config, &id)?;
            }
            (Kind::XinGoal, Control::Remove) => store::remove_goal(&config, &id)?,
            (Kind::Cron, _) => anyhow::bail!("invalid Xin kind"),
        }
        if matches!(operation, Control::Remove) {
            Ok(Some(json!({"id":id,"removed":true})))
        } else {
            visible(&config, &principal, kind, &id)
        }
    })
    .await
}

fn inventory_routes(mut routes: Router<AppState>, kind: Kind, path: &str) -> Router<AppState> {
    let collection = get(
        move |State(state): State<AppState>,
              Extension(principal): Extension<ApiPrincipal>,
              Query(filter): Query<Filter>| async move { list(state, principal, filter, kind).await },
    );
    let collection = match kind {
        Kind::XinGoal => collection.post(goals::create),
        _ => collection.post(tasks::create),
    };
    routes = routes.route(path, collection).route(
        &format!("{path}/{{id}}"),
        get(
            move |State(state): State<AppState>,
                  Extension(principal): Extension<ApiPrincipal>,
                  Path(id): Path<String>| async move { item(state, principal, id, kind).await },
        )
        .delete(
            move |State(state): State<AppState>,
                  Extension(principal): Extension<ApiPrincipal>,
                  Path(id): Path<String>,
                  body: Bytes| async move { control(state, principal, id, kind, Control::Remove, body).await },
        ),
    );
    for (operation, suffix) in [(Control::Pause, "pause"), (Control::Resume, "resume")] {
        routes = routes.route(
            &format!("{path}/{{id}}/{suffix}"),
            post(
                move |State(state): State<AppState>,
                      Extension(principal): Extension<ApiPrincipal>,
                      Path(id): Path<String>,
                      body: Bytes| async move { control(state, principal, id, kind, operation, body).await },
            ),
        );
    }
    routes
}

pub(super) fn router(state: AppState) -> Router<AppState> {
    let mut routes = Router::new();
    routes = inventory_routes(routes, Kind::XinTask, "/xin/tasks");
    routes = inventory_routes(routes, Kind::XinGoal, "/xin/goals");
    routes = routes
        .route("/xin/tasks/{id}/run", post(tasks::run))
        .route("/xin/tasks/{id}/cancel", post(tasks::cancel))
        .route("/xin/tasks/{id}/runs", get(tasks::runs))
        .route("/xin/tasks/{id}/events", get(tasks::events))
        .route("/xin/goals/{id}/run", post(goals::run))
        .route("/xin/goals/{id}/cancel", post(goals::cancel))
        .route("/xin/goals/{id}/steps", get(goals::steps).post(goals::add_step))
        .route("/xin/goals/{id}/runs", get(goals::runs))
        .route("/xin/goals/{id}/events", get(goals::events))
        .route("/xin/steps/{id}", get(steps::get).delete(steps::remove))
        .route("/xin/steps/{id}/retry", post(steps::retry))
        .route("/xin/steps/{id}/skip", post(steps::skip));
    routes.route_layer(axum::middleware::from_fn_with_state(state, super::capabilities::guard))
}
