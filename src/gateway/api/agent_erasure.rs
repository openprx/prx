//! Owner-authenticated history erasure. The store persists the fence before
//! cancellation; no successful response precedes verified payload removal.
use super::{ApiPrincipal, AppState, capabilities::coded_error};
use crate::memory::agent_erasure::{ErasePrepared, EraseWork, ErasureRefusal, ErasureStep, HistoryErase};
use anyhow::Context;
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::time::Duration;

pub(super) fn failure(error: &anyhow::Error, purge: bool) -> Response {
    let step: Option<&ErasureStep> = error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<ErasureStep>())
        .last();
    if step.is_some() || error.downcast_ref::<ErasureRefusal>().is_none() {
        tracing::warn!(step=?step,error_kind=%crate::agent::diagnostics::error_class(error),"agent erasure did not complete");
    }
    let (status, code) = match error.downcast_ref::<ErasureRefusal>() {
        Some(ErasureRefusal::IdempotencyConflict) => (StatusCode::CONFLICT, "idempotency_conflict"),
        Some(ErasureRefusal::NotRetired) => (StatusCode::CONFLICT, "agent_not_retired"),
        Some(ErasureRefusal::Unknown) => (StatusCode::NOT_FOUND, "agent_unknown"),
        Some(ErasureRefusal::Unsupported) => (StatusCode::CONFLICT, "agent_backend_unsupported"),
        Some(ErasureRefusal::RevisionConflict(current)) => {
            return super::capabilities::coded_error_with(
                StatusCode::CONFLICT,
                "revision_conflict",
                "the config revision changed",
                Some(("current_revision", current)),
            );
        }
        Some(ErasureRefusal::IncarnationMismatch(current)) => {
            return super::capabilities::coded_error_with(
                StatusCode::CONFLICT,
                "incarnation_mismatch",
                "the incarnation changed",
                Some(("current_incarnation", current)),
            );
        }
        Some(ErasureRefusal::Pending) => (
            StatusCode::SERVICE_UNAVAILABLE,
            if purge { "purge_pending" } else { "history_pending" },
        ),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            if purge { "purge_pending" } else { "history_pending" },
        ),
    };
    let message = match code {
        "idempotency_conflict" => "this idempotency key belongs to another request",
        "agent_not_retired" => "retire the named agent before requesting purge",
        "agent_unknown" => "no such agent; reconcile the agent inventory",
        "agent_backend_unsupported" => "the memory backend does not support agent erasure",
        _ => "agent erasure is incomplete; retry with the same idempotency key",
    };
    coded_error(status, code, message)
}

pub(super) fn idempotency_key(headers: &HeaderMap) -> Result<String, Box<Response>> {
    match headers.get("Idempotency-Key").and_then(|value| value.to_str().ok()) {
        Some(value) if (16..=128).contains(&value.len()) && value.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) => {
            Ok(value.to_owned())
        }
        _ => Err(Box::new(coded_error(
            StatusCode::BAD_REQUEST,
            "idempotency_key_required",
            "Idempotency-Key must be 16 to 128 printable ASCII bytes",
        ))),
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct EraseBody {
    #[serde(default)]
    forget_writes: bool,
}

pub(super) async fn delete_history(
    State(state): State<AppState>,
    Path((session, agent)): Path<(String, String)>,
    Extension(principal): Extension<ApiPrincipal>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    history(state, (session, agent), principal, headers, uri, body, false).await
}

/// Read the exact incarnation needed by the paired terminal erase operation.
pub(super) async fn get_terminal_history(
    State(state): State<AppState>,
    Path((session, agent)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !super::owner_authenticated(&state, &headers) {
        return coded_error(
            StatusCode::UNAUTHORIZED,
            "auth_failed",
            "a paired owner bearer is required",
        );
    }
    let config = state.config.load_full();
    match crate::runtime::blocking::spawn_blocking(move || {
        let owner = crate::chat::chat_runtime_envelope(&config.workspace_id(), &session).resolved_owner_id();
        let runtime = crate::messaging::runtime::MessagingRuntime::for_config(&config)?;
        let target = runtime.address(&owner, &session, &agent);
        runtime.resolve_scope(&target).map_err(anyhow::Error::from)
    })
    .await
    {
        Ok(Ok(scope)) => {
            Json(serde_json::json!({"incarnation":scope.incarnation,"generation":scope.generation})).into_response()
        }
        _ => coded_error(
            StatusCode::NOT_FOUND,
            "session_unknown",
            "no terminal session of this installation has this key",
        ),
    }
}

/// Paired local operators may erase their terminal sessions without rebinding
/// them to the Console owner or trusting an owner supplied in request JSON.
pub(super) async fn delete_terminal_history(
    State(state): State<AppState>,
    Path(path): Path<(String, String)>,
    Extension(principal): Extension<ApiPrincipal>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    history(state, path, principal, headers, uri, body, true).await
}

async fn history(
    state: AppState,
    (session, agent): (String, String),
    mut principal: ApiPrincipal,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
    terminal: bool,
) -> Response {
    if !super::owner_authenticated(&state, &headers) {
        return coded_error(
            StatusCode::UNAUTHORIZED,
            "auth_failed",
            "a paired owner bearer is required",
        );
    }
    if uri.query().is_some() {
        return coded_error(
            StatusCode::BAD_REQUEST,
            "field_invalid",
            "this route takes no query parameters",
        );
    }
    let name = match crate::config::agent_name::AgentName::parse(&agent) {
        Ok(name) if name.is_main() || !name.is_reserved() => name,
        _ => return coded_error(StatusCode::BAD_REQUEST, "agent_invalid", "invalid agent name"),
    };
    // The terminal owner is derived exclusively from this installation's workspace.
    if terminal {
        let config = state.config.load_full();
        let owner = crate::chat::chat_runtime_envelope(&config.workspace_id(), &session).resolved_owner_id();
        let target_session = session.clone();
        let target_agent = agent.clone();
        let selected_owner = owner.clone();
        let known = crate::runtime::blocking::spawn_blocking(move || {
            let runtime = crate::messaging::runtime::MessagingRuntime::for_config(&config)?;
            let target = runtime.address(&selected_owner, &target_session, &target_agent);
            runtime.resolve_scope(&target).map_err(anyhow::Error::from)
        })
        .await;
        if !matches!(known, Ok(Ok(_))) {
            return coded_error(
                StatusCode::NOT_FOUND,
                "session_unknown",
                "no terminal session of this installation has this key",
            );
        }
        principal.owner_id = owner;
    } else {
        // Ownership is checked before idempotency or incarnation disclosure.
        match state.mem.conversation_session_owner(&session).await {
            Ok(Some(row))
                if row.channel == crate::memory::CALLER_KEYED_SESSION_CHANNEL
                    && row.owner_id.as_deref() == Some(principal.owner_id.as_str()) => {}
            Ok(_) => {
                return coded_error(
                    StatusCode::NOT_FOUND,
                    "session_unknown",
                    "no caller-keyed session of this owner has this id",
                );
            }
            Err(error) => return failure(&error, false),
        }
    }
    let key = match idempotency_key(&headers) {
        Ok(key) => key,
        Err(response) => return *response,
    };
    let incarnation = match headers
        .get(header::IF_MATCH)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim_matches('"'))
    {
        Some(value) if uuid::Uuid::parse_str(value).is_ok_and(|id| id.to_string() == value) => value.to_owned(),
        _ => {
            return coded_error(
                StatusCode::BAD_REQUEST,
                "field_invalid",
                "If-Match must name a non-null incarnation UUID",
            );
        }
    };
    let body = if body.is_empty() {
        EraseBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(body) => body,
            Err(_) => {
                return coded_error(
                    StatusCode::BAD_REQUEST,
                    "field_invalid",
                    "the body must be an object with optional boolean forget_writes",
                );
            }
        }
    };
    let config = state.config.load_full();
    let owner = principal.owner_id.clone();
    let request = HistoryErase {
        workspace: config.workspace_id().into_owned(),
        owner: principal.owner_id,
        session: session.clone(),
        agent: agent.clone(),
        incarnation,
        key,
        forget_writes: body.forget_writes,
        configured: name.is_main() || config.agents.contains_key(&agent),
    };
    let memory = std::sync::Arc::clone(&state.mem);
    let prepared = crate::runtime::blocking::spawn_blocking(move || {
        let registry = memory.agent_registry().ok_or(ErasureRefusal::Unsupported)?;
        registry
            .begin_history_erase(&request)
            .context(ErasureStep::PrepareHistory)
    })
    .await;
    // An accepted erase ends the session's "allow for this session" answers:
    // the next call of such a tool asks again. In memory, idempotent, and it
    // cannot fail the erase.
    let work = match prepared {
        Ok(Ok(ErasePrepared::Replay(receipt))) => {
            state.rf_approvals.end_session_allowances(&owner, &session);
            crate::observability::awareness::AwarenessHub::global().purge_erased(&[
                crate::observability::awareness::ErasureTag::Session(session.as_str().into()),
            ]);
            return Json(receipt).into_response();
        }
        Ok(Ok(ErasePrepared::Work(work))) => work,
        Ok(Err(error)) => return failure(&error, false),
        Err(error) => return failure(&error.into(), false),
    };
    state.rf_approvals.end_session_allowances(&owner, &session);
    if let Err(error) = drain(&work).await.context(ErasureStep::DrainJobs) {
        return failure(&error, false);
    }
    let history_runs = work.runs.clone();
    let memory = std::sync::Arc::clone(&state.mem);
    match crate::runtime::blocking::spawn_blocking(move || {
        memory
            .agent_registry()
            .ok_or(ErasureRefusal::Unsupported)?
            .finish_history_erase(&work)
            .context(ErasureStep::FinishHistory)
    })
    .await
    {
        Ok(Ok(receipt)) => {
            let mut erase_tags = Vec::with_capacity(1 + history_runs.len());
            erase_tags.push(crate::observability::awareness::ErasureTag::Session(
                session.as_str().into(),
            ));
            for run_id in &history_runs {
                erase_tags.push(crate::observability::awareness::ErasureTag::Run(run_id.as_str().into()));
            }
            crate::observability::awareness::AwarenessHub::global().purge_erased(&erase_tags);
            // The erased session starts without usage anchors if it is created again.
            crate::context::budget::session_reserves::forget_session_tool_surface_reserve(&session);
            let surface = if terminal { "terminal" } else { "gateway" };
            let mut identity = crate::hooks::HookIdentity::for_session_key(session.clone(), surface);
            identity.owner = Some(owner);
            identity.agent = Some(agent.clone());
            state
                .hooks
                .emit_for(
                    &identity,
                    crate::hooks::HookEvent::SessionEnded,
                    serde_json::json!({
                        "reason": "history_erased",
                        "surface": surface,
                        "agent": agent,
                        "forget_writes": body.forget_writes,
                    }),
                )
                .await;
            Json(receipt).into_response()
        }
        Ok(Err(error)) => failure(&error, false),
        Err(error) => failure(&error.into(), false),
    }
}

pub(super) async fn drain(work: &EraseWork) -> anyhow::Result<()> {
    let work_to_drain = async {
        // Erase cached replies before signalling, so a concurrent poll cannot
        // read the result while cancellation is being joined.
        for job in &work.jobs {
            let id = uuid::Uuid::parse_str(job)?;
            crate::gateway::jobs::erase(id);
            if let Some(id) = crate::gateway::jobs::work_id_of(id) {
                if crate::runtime::registry::kill(id, true).await.iter().any(|result| {
                    matches!(
                        result.outcome,
                        crate::runtime::registry::KillOutcome::Requested
                            | crate::runtime::registry::KillOutcome::NotKillable
                    )
                }) {
                    return Err(ErasureRefusal::Pending.into());
                }
            }
        }
        for item in crate::runtime::registry::snapshot_all() {
            if item
                .run_id
                .as_deref()
                .is_some_and(|run| work.runs.iter().any(|id| id == run))
            {
                if crate::runtime::registry::kill(item.id, true)
                    .await
                    .iter()
                    .any(|result| {
                        matches!(
                            result.outcome,
                            crate::runtime::registry::KillOutcome::Requested
                                | crate::runtime::registry::KillOutcome::NotKillable
                        )
                    })
                {
                    return Err(ErasureRefusal::Pending.into());
                }
            }
        }
        for job in &work.jobs {
            if crate::gateway::jobs::snapshot(uuid::Uuid::parse_str(job)?).is_some_and(|job| job.status == "running") {
                return Err(ErasureRefusal::Pending.into());
            }
        }
        Ok(())
    };
    tokio::time::timeout(Duration::from_secs(10), work_to_drain)
        .await
        .map_err(|_| ErasureRefusal::Pending)?
}

pub(super) async fn post_purge(
    State(state): State<AppState>,
    Path(agent): Path<String>,
    Extension(principal): Extension<ApiPrincipal>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    if !super::owner_authenticated(&state, &headers) {
        return coded_error(
            StatusCode::UNAUTHORIZED,
            "auth_failed",
            "a paired owner bearer is required",
        );
    }
    if uri.query().is_some()
        || (!body.is_empty() && serde_json::from_slice::<serde_json::Value>(&body).ok() != Some(serde_json::json!({})))
    {
        return coded_error(
            StatusCode::BAD_REQUEST,
            "field_invalid",
            "purge takes no query parameters or body fields",
        );
    }
    match crate::config::agent_name::AgentName::parse(&agent) {
        Ok(name) if !name.is_reserved() => {}
        _ => return coded_error(StatusCode::BAD_REQUEST, "agent_invalid", "purge requires a named agent"),
    }
    let key = match idempotency_key(&headers) {
        Ok(key) => key,
        Err(response) => return *response,
    };
    let expected = match super::config::if_match_revision(&headers) {
        Ok(Some(revision)) => revision,
        _ => {
            return coded_error(
                StatusCode::BAD_REQUEST,
                "field_invalid",
                "If-Match must name a configuration revision",
            );
        }
    };
    if let Some(refused) = super::agents::purge_referenced(&state, &agent) {
        return refused;
    }
    let desired = state.config.desired();
    let Some(current) = crate::config::manage::ConfigTransactions::base_revision(&desired) else {
        return coded_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "storage_unavailable",
            "no config revision is available",
        );
    };
    let owner = principal.owner_id.clone();
    let request = crate::memory::agent_erasure::AgentPurge {
        workspace: desired.config.workspace_id().into_owned(),
        owner: principal.owner_id,
        agent: agent.clone(),
        key,
        expected_revision: expected,
        current_revision: current,
    };
    let memory = std::sync::Arc::clone(&state.mem);
    let prepared = crate::runtime::blocking::spawn_blocking(move || {
        memory
            .agent_registry()
            .ok_or(ErasureRefusal::Unsupported)?
            .begin_agent_purge(&request)
            .context(ErasureStep::PreparePurge)
    })
    .await;
    // An accepted purge ends the agent's session allowances of this owner;
    // other agents and other owners keep theirs.
    let work = match prepared {
        Ok(Ok(ErasePrepared::Replay(receipt))) => {
            state.rf_approvals.end_agent_allowances(&owner, &agent);
            crate::observability::awareness::AwarenessHub::global().purge_erased(&[
                crate::observability::awareness::ErasureTag::Agent(agent.as_str().into()),
            ]);
            return Json(receipt).into_response();
        }
        Ok(Ok(ErasePrepared::Work(work))) => work,
        Ok(Err(error)) => return failure(&error, true),
        Err(error) => return failure(&error.into(), true),
    };
    state.rf_approvals.end_agent_allowances(&owner, &agent);
    if let Err(error) = drain(&work).await.context(ErasureStep::DrainJobs) {
        return failure(&error, true);
    }
    let memory = std::sync::Arc::clone(&state.mem);
    let erased_work = work.clone();
    match crate::runtime::blocking::spawn_blocking(move || {
        memory
            .agent_registry()
            .ok_or(ErasureRefusal::Unsupported)?
            .finish_history_erase(&erased_work)
            .context(ErasureStep::FinishHistory)
    })
    .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => return failure(&error, true),
        Err(error) => return failure(&error.into(), true),
    }
    // Every bridge account the agent has named (its rows, outbox, waiting
    // input, files and data key) goes in the same purge. The account records
    // stay until the purge completes, so a repeated purge after a failure here
    // erases them again.
    let desired = state.config.desired();
    let config = desired.config.clone();
    let workspace = config.workspace_id().into_owned();
    let accounts = match bridge_accounts(&state, &config, &workspace, &agent).await {
        Ok(accounts) => accounts,
        Err(error) => return failure(&error.context(ErasureStep::EraseSideStores), true),
    };
    let mut first_failure = None;
    for account in &accounts {
        if let Err(error) = crate::channels::ramflux::erase_account_data(&config, &state.mem, account)
            .await
            .context(ErasureStep::EraseSideStores)
        {
            // The other accounts are still erased; the purge is pending.
            first_failure.get_or_insert(error);
        }
    }
    if let Some(error) = first_failure {
        return failure(&error, true);
    }
    if let Err(response) = super::agents::purge_config(&state, &agent, &headers).await {
        return *response;
    }
    let purge_runs = work.runs.clone();
    let memory = std::sync::Arc::clone(&state.mem);
    let agent_key = crate::gateway::agent_lifecycle::agent_key(&agent);
    match crate::runtime::blocking::spawn_blocking(move || {
        let registry = memory.agent_registry().ok_or(ErasureRefusal::Unsupported)?;
        let receipt = registry.finish_agent_purge(&work).context(ErasureStep::FinishPurge)?;
        // A record left behind only repeats an erase that already ran.
        if registry.forget_rf_accounts(&workspace, &agent_key).is_err() {
            tracing::warn!("the purged agent's rf account records could not be removed");
        }
        Ok::<_, anyhow::Error>(receipt)
    })
    .await
    {
        Ok(Ok(receipt)) => {
            let mut erase_tags = Vec::with_capacity(1 + accounts.len() + purge_runs.len());
            erase_tags.push(crate::observability::awareness::ErasureTag::Agent(
                agent.as_str().into(),
            ));
            for account in &accounts {
                erase_tags.push(crate::observability::awareness::ErasureTag::rf_account(account));
            }
            for run_id in &purge_runs {
                erase_tags.push(crate::observability::awareness::ErasureTag::Run(run_id.as_str().into()));
            }
            crate::observability::awareness::AwarenessHub::global().purge_erased(&erase_tags);
            Json(receipt).into_response()
        }
        Ok(Err(error)) => failure(&error, true),
        Err(error) => failure(&error.into(), true),
    }
}

/// The rf accounts the purge of `agent` erases: the one its record names now
/// and every one recorded for it, without an account another configured
/// agent names now (its data is that agent's).
async fn bridge_accounts(
    state: &AppState,
    config: &crate::config::Config,
    workspace: &str,
    agent: &str,
) -> anyhow::Result<Vec<String>> {
    let memory = std::sync::Arc::clone(&state.mem);
    let key = crate::gateway::agent_lifecycle::agent_key(agent);
    let workspace = workspace.to_owned();
    let recorded = crate::runtime::blocking::spawn_blocking(move || {
        memory
            .agent_registry()
            .ok_or(ErasureRefusal::Unsupported)?
            .rf_accounts(&workspace, &key)
    })
    .await??;
    let mut accounts: std::collections::BTreeSet<String> = recorded
        .into_iter()
        .filter(|account| {
            !config
                .agents
                .iter()
                .any(|(name, other)| name != agent && other.rf_account_id.as_deref() == Some(account.as_str()))
        })
        .collect();
    accounts.extend(config.agents.get(agent).and_then(|record| record.rf_account_id.clone()));
    accounts.retain(|account| !account.trim().is_empty());
    Ok(accounts.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::Memory;
    use std::sync::Arc;

    #[tokio::test]
    async fn delete_history_emits_session_ended_hook() {
        let dir = tempfile::TempDir::new().expect("test: tempdir");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).expect("test: workspace");
        let log_file = dir.path().join("erasure-session-ended.jsonl");
        let capture_cmd = format!(
            "cat >> '{}'; printf '\\n' >> '{}'",
            log_file.display(),
            log_file.display()
        );
        std::fs::write(
            workspace.join("hooks.json"),
            serde_json::json!({
                "hooks": {
                    "session_ended": [{
                        "command": "sh",
                        "args": ["-c", capture_cmd],
                        "stdin_json": true
                    }]
                }
            })
            .to_string(),
        )
        .expect("test: hooks.json");

        let mut config = crate::config::Config::default();
        config.workspace_dir = workspace.clone();
        config.config_path = dir.path().join("config.toml");
        config.gateway.require_pairing = true;
        let token = "prx_agent_erasure_hook_test_token";
        let token_hash = crate::security::pairing::hash_token(token);
        config.gateway.paired_tokens = vec![token_hash.clone()];

        let sqlite = Arc::new(crate::memory::SqliteMemory::new(&workspace).expect("test: sqlite"));
        let memory: Arc<dyn Memory> = sqlite;
        let owner_id = "owner:ws:keyed:test";
        let session_key = "rf-session-erase-hook-1";
        let claim = memory
            .claim_conversation_session(session_key, owner_id)
            .await
            .expect("test: claim session");
        assert!(matches!(claim, crate::memory::SessionClaim::Created));

        let registry = memory.agent_registry().expect("test: agent registry");
        let revision = "a".repeat(64);
        let incarnation = registry
            .resolve_incarnation(&config.workspace_id(), owner_id, "m", &revision, &|| Ok(()))
            .expect("test: resolve incarnation")
            .expect("test: admitted incarnation");

        let hooks = Arc::new(
            crate::hooks::HookManager::new(workspace.clone()).allowing_workspace_hooks(dir.path().join("hooks")),
        );
        let state = AppState {
            rf_streams: Default::default(),
            rf_approvals: Default::default(),
            console_diy: Default::default(),
            console_traces: Default::default(),
            browser_live: Default::default(),
            config: crate::config::new_shared(config),
            provider: Arc::new(crate::providers::router::MockEnvProvider::from_env()),
            model: "test-model".into(),
            temperature: 0.0,
            mem: memory,
            auto_save: false,
            tools_registry: Arc::new(vec![]),
            mcp_tool: None,
            turn_runtime: None,
            hooks: Arc::clone(&hooks),
            webhook_token_hash: None,
            webhook_signing_secret: None,
            pairing: Arc::new(crate::security::pairing::PairingGuard::new(true, &[token_hash])),
            trust_forwarded_headers: false,
            rate_limiter: Arc::new(crate::gateway::GatewayRateLimiter::new(100, 100, 100, 100)),
            idempotency_store: Arc::new(crate::gateway::IdempotencyStore::new(Duration::from_secs(300), 1000)),
            whatsapp: None,
            signal: None,
            whatsapp_app_secret: None,
            linq: None,
            linq_signing_secret: None,
            nextcloud_talk: None,
            nextcloud_talk_webhook_secret: None,
            observer: Arc::new(crate::observability::NoopObserver),
            start_time: std::time::Instant::now(),
            gateway_port: 0,
            logs_broadcast_tx: tokio::sync::broadcast::channel(16).0,
            #[cfg(feature = "wasm-plugins")]
            plugin_runtime: None,
        };

        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            header::HeaderValue::from_str(&format!("Bearer {token}")).expect("test: auth header"),
        );
        headers.insert(
            "Idempotency-Key",
            header::HeaderValue::from_static("erase-hook-test-idempotency-key-01"),
        );
        headers.insert(
            header::IF_MATCH,
            header::HeaderValue::from_str(&incarnation).expect("test: if-match header"),
        );

        let response = delete_history(
            State(state),
            Path((session_key.to_owned(), "main".to_owned())),
            Extension(ApiPrincipal {
                owner_id: owner_id.to_owned(),
            }),
            headers,
            Uri::from_static("/api/sessions/rf-session-erase-hook-1/agents/main/history"),
            Bytes::new(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        assert!(hooks.drain(Duration::from_secs(5)).await);
        let raw = std::fs::read_to_string(&log_file).expect("test: read erasure hook log");
        let events: Vec<serde_json::Value> = raw
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("test: json"))
            .collect();
        assert_eq!(events.len(), 1, "expected 1 session_ended event, got: {events:?}");
        let event = events.first().expect("test: session_ended event");
        assert_eq!(
            event.get("event").and_then(serde_json::Value::as_str),
            Some("session_ended")
        );
        assert_eq!(event.get("origin").and_then(serde_json::Value::as_str), Some("gateway"));
        assert_eq!(
            event.get("session").and_then(serde_json::Value::as_str),
            Some(session_key)
        );
        assert_eq!(event.get("owner").and_then(serde_json::Value::as_str), Some(owner_id));
        assert_eq!(event.get("agent").and_then(serde_json::Value::as_str), Some("main"));
        assert_eq!(
            event.pointer("/data/reason").and_then(serde_json::Value::as_str),
            Some("history_erased")
        );
        assert_eq!(
            event.pointer("/data/surface").and_then(serde_json::Value::as_str),
            Some("gateway")
        );
    }
}
