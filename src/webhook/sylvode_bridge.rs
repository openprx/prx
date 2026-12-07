//! Daemon supervisor runtime for the native Sylvode SSE connector and
//! interactive Ramflux card approval writeback bridge (`SV-52`).
//!
//! End-to-end flow:
//! 1. `prx daemon` supervises [`run_daemon_connector`] whenever `[webhook.sylvode]`
//!    is enabled with a `base_url`.
//! 2. Incoming `sylvode.delegated_event.v2` `approval.requested` events carrying
//!    an `action_token` are projected into standard interactive Ramflux
//!    `reply.surface` cards (`Warning` + `KeyValue` + `ActionGroup` with
//!    `Approve` / `primary` and `Reject` / `danger` buttons — never binding
//!    Ramflux's internal `Approval` host slot, and never exposing `action_token`
//!    on the wire).
//! 3. When a user clicks a button in Ramflux GUI, `inbound.surface_action` is
//!    intercepted by [`handle_surface_action`], which executes
//!    `POST /api/v1/oauth/actions/execute` with `Authorization: Bearer <token>`,
//!    a deterministic `Idempotency-Key`, and `{"action_token", "action", "payload"}`.

use crate::channels::ramflux::RamfluxChannel;
use crate::channels::ramflux::unsolicited::{self, UnsolicitedSurfaceSpec};
use crate::channels::rich::{SurfaceAction, SurfaceActionInbound, SurfaceBlock};
use crate::config::Config;
use crate::webhook::sylvode_stream::{
    DELEGATED_ACTION_APPROVE_DRAFT, DELEGATED_ACTION_REJECT_DRAFT, DelegatedActionHttpError, DelegatedActionRequest,
    SylvodeCursorStore, SylvodeEventFrame, SylvodeRoutedEvent, SylvodeStreamClient, SylvodeStreamItem,
    SylvodeStreamStopReason,
};
use anyhow::Result;
use parking_lot::Mutex as ParkingMutex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Environment variable fallback for `[webhook.sylvode].token`.
pub const SYLVODE_TOKEN_ENV: &str = "OPENPRX_SYLVODE_TOKEN";

/// Environment variable fallback for `[webhook.sylvode].refresh_token`.
pub const SYLVODE_REFRESH_TOKEN_ENV: &str = "OPENPRX_SYLVODE_REFRESH_TOKEN";

const BRIDGE_DELIVERY_MAX_ATTEMPTS: usize = 15;
const BRIDGE_DELIVERY_RETRY_INTERVAL: Duration = Duration::from_secs(2);

const MAX_PENDING_APPROVALS: usize = 512;
const PENDING_APPROVAL_TTL: Duration = Duration::from_secs(3600);
const MAX_SURFACE_ID_CHARS: usize = 64;
const MAX_TEXT_FIELD_CHARS: usize = 400;

const BUTTON_ID_APPROVE: &str = "Approve";
const BUTTON_ID_REJECT: &str = "Reject";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PendingKey {
    conversation_id: String,
    surface_id: String,
}

struct PendingDelegatedApproval {
    client: Arc<SylvodeStreamClient>,
    event_id: String,
    action_token: Zeroizing<String>,
    action_map: BTreeMap<String, String>,
    created_at: Instant,
    in_flight: bool,
}

#[derive(Default)]
struct PendingApprovalRegistry {
    entries: HashMap<PendingKey, PendingDelegatedApproval>,
}

impl PendingApprovalRegistry {
    fn prune_expired(&mut self, now: Instant) {
        self.entries
            .retain(|_, entry| now.saturating_duration_since(entry.created_at) < PENDING_APPROVAL_TTL);
    }

    fn insert(&mut self, key: PendingKey, entry: PendingDelegatedApproval) {
        let now = Instant::now();
        self.prune_expired(now);
        while self.entries.len() >= MAX_PENDING_APPROVALS {
            let oldest_key = self
                .entries
                .iter()
                .min_by_key(|(_, candidate)| candidate.created_at)
                .map(|(candidate_key, _)| candidate_key.clone());
            let Some(oldest) = oldest_key else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.entries.insert(key, entry);
    }

    fn remove(&mut self, key: &PendingKey) {
        self.entries.remove(key);
    }
}

static PENDING_APPROVALS: LazyLock<ParkingMutex<PendingApprovalRegistry>> =
    LazyLock::new(|| ParkingMutex::new(PendingApprovalRegistry::default()));

/// Resolve the bearer token for `[webhook.sylvode]` from config or
/// `OPENPRX_SYLVODE_TOKEN`.
#[must_use]
pub fn resolve_bearer_token(config: &Config) -> Option<Zeroizing<String>> {
    if let Some(configured) = config
        .webhook
        .sylvode
        .token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(Zeroizing::new(configured.to_owned()));
    }
    std::env::var(SYLVODE_TOKEN_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(Zeroizing::new)
}

/// Resolve the optional OAuth 2.1 refresh token for `[webhook.sylvode]` from
/// config or `OPENPRX_SYLVODE_REFRESH_TOKEN`.
#[must_use]
pub fn resolve_refresh_token(config: &Config) -> Option<Zeroizing<String>> {
    if let Some(configured) = config
        .webhook
        .sylvode
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(Zeroizing::new(configured.to_owned()));
    }
    std::env::var(SYLVODE_REFRESH_TOKEN_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(Zeroizing::new)
}

/// Supervise the configured Sylvode SSE connector inside `prx daemon`.
///
/// Acknowledges component readiness immediately and maintains a periodic
/// health heartbeat so config-generation updates (such as `/api/agents`)
/// never block on remote stream availability. Missing credentials or terminal
/// auth/control stops park cleanly until `cancel` fires (for example on config
/// hot-reload or daemon shutdown) so the supervisor never hot-loops against
/// rejected credentials.
pub async fn run_daemon_connector(config: &Config, cancel: CancellationToken) -> Result<()> {
    const COMPONENT: &str = "sylvode_stream";
    const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);

    crate::health::mark_component_ok(COMPONENT);
    let heartbeat_cancel = cancel.child_token();
    let heartbeat_task = tokio::spawn({
        let heartbeat_cancel = heartbeat_cancel.clone();
        async move {
            let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = heartbeat_cancel.cancelled() => break,
                    _ = ticker.tick() => crate::health::mark_component_ok(COMPONENT),
                }
            }
        }
    });

    let outcome = run_daemon_connector_inner(config, cancel).await;
    heartbeat_cancel.cancel();
    let _ = heartbeat_task.await;
    outcome
}

async fn run_daemon_connector_inner(config: &Config, cancel: CancellationToken) -> Result<()> {
    let sylvode_cfg = &config.webhook.sylvode;
    if !sylvode_cfg.configured() {
        cancel.cancelled().await;
        return Ok(());
    }

    let Some(token) = resolve_bearer_token(config) else {
        tracing::warn!(
            connector_id = %sylvode_cfg.connector_id,
            env_var = SYLVODE_TOKEN_ENV,
            "sylvode connector enabled but no bearer token is configured; waiting for config reload"
        );
        cancel.cancelled().await;
        return Ok(());
    };

    let cursor_store = SylvodeCursorStore::new(&config.workspace_dir);
    let refresh_token = resolve_refresh_token(config);
    let client = Arc::new(
        SylvodeStreamClient::new(sylvode_cfg.clone(), token.as_str(), cursor_store)?.with_refresh_token(refresh_token),
    );
    let workspace_dir = config.workspace_dir.clone();
    let ramflux_channel = sylvode_cfg.ramflux_channel.clone();
    let ramflux_conversation_id = sylvode_cfg
        .ramflux_conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let connector_id = sylvode_cfg.connector_id.clone();

    let run_client = Arc::clone(&client);
    let callback_cancel = cancel.clone();
    let stop_reason = client
        .run(cancel.clone(), move |item| {
            let run_client = Arc::clone(&run_client);
            let workspace_dir = workspace_dir.clone();
            let ramflux_channel = ramflux_channel.clone();
            let ramflux_conversation_id = ramflux_conversation_id.clone();
            let connector_id = connector_id.clone();
            let item_cancel = callback_cancel.clone();
            async move {
                match item {
                    SylvodeStreamItem::Event(routed) => {
                        handle_stream_event(
                            &run_client,
                            &workspace_dir,
                            ramflux_channel.as_deref(),
                            ramflux_conversation_id.as_deref(),
                            &connector_id,
                            &routed,
                            &item_cancel,
                        )
                        .await?;
                    }
                    SylvodeStreamItem::Control(control) => {
                        tracing::info!(
                            connector_id = %connector_id,
                            control_type = control.control_type.as_str(),
                            "sylvode daemon connector observed control frame"
                        );
                    }
                }
                Ok(())
            }
        })
        .await?;

    match stop_reason {
        SylvodeStreamStopReason::Cancelled => Ok(()),
        SylvodeStreamStopReason::AuthRejected(status_code) => {
            tracing::warn!(
                connector_id = %sylvode_cfg.connector_id,
                status_code,
                "sylvode daemon connector stopped due to rejected credentials; waiting for config reload"
            );
            cancel.cancelled().await;
            Ok(())
        }
        SylvodeStreamStopReason::ControlStop(control_type) => {
            tracing::warn!(
                connector_id = %sylvode_cfg.connector_id,
                control_type = control_type.as_str(),
                "sylvode daemon connector stopped by server control frame; waiting for config reload"
            );
            cancel.cancelled().await;
            Ok(())
        }
    }
}

async fn handle_stream_event(
    client: &Arc<SylvodeStreamClient>,
    workspace_dir: &std::path::Path,
    ramflux_channel: Option<&str>,
    ramflux_conversation_id: Option<&str>,
    connector_id: &str,
    routed: &SylvodeRoutedEvent,
    cancel: &CancellationToken,
) -> Result<()> {
    tracing::info!(
        connector_id = %connector_id,
        event_id = %routed.event.id,
        event_type = %routed.event.event_type,
        local_project_id = routed.local_project_id.as_deref().unwrap_or(""),
        has_action_token = routed.event.action_token.is_some(),
        "sylvode daemon connector received event"
    );

    if routed.event.event_type != "approval.requested" {
        return Ok(());
    }

    let Some(action_token) = routed
        .event
        .action_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(());
    };

    let Some(conversation_id) = ramflux_conversation_id else {
        tracing::debug!(
            connector_id = %connector_id,
            event_id = %routed.event.id,
            "skipping ramflux approval card delivery: webhook.sylvode.ramflux_conversation_id is unset"
        );
        return Ok(());
    };

    let (spec, action_map) = build_approval_card_surface(&routed.event);
    let key = PendingKey {
        conversation_id: conversation_id.to_owned(),
        surface_id: spec.surface_id.clone(),
    };
    PENDING_APPROVALS.lock().insert(
        key.clone(),
        PendingDelegatedApproval {
            client: Arc::clone(client),
            event_id: routed.event.id.clone(),
            action_token: Zeroizing::new(action_token.to_owned()),
            action_map,
            created_at: Instant::now(),
            in_flight: false,
        },
    );

    let mut last_reason = "bridge unavailable";
    for attempt in 0..BRIDGE_DELIVERY_MAX_ATTEMPTS {
        let outcome = unsolicited::start_surface_on(workspace_dir, ramflux_channel, conversation_id, spec.clone());
        if outcome.is_started() {
            return Ok(());
        }
        last_reason = outcome.reason();
        if attempt + 1 < BRIDGE_DELIVERY_MAX_ATTEMPTS {
            tracing::debug!(
                connector_id = %connector_id,
                event_id = %routed.event.id,
                attempt = attempt + 1,
                reason = last_reason,
                "waiting for ramflux bridge before delivering sylvode approval card"
            );
            tokio::select! {
                () = cancel.cancelled() => {
                    PENDING_APPROVALS.lock().remove(&key);
                    return Ok(());
                }
                () = tokio::time::sleep(BRIDGE_DELIVERY_RETRY_INTERVAL) => {}
            }
        }
    }

    PENDING_APPROVALS.lock().remove(&key);
    tracing::warn!(
        connector_id = %connector_id,
        event_id = %routed.event.id,
        conversation_id = %conversation_id,
        reason = last_reason,
        "failed to deliver sylvode approval card to ramflux bridge; deferring cursor advance"
    );
    anyhow::bail!("ramflux approval card delivery deferred: {last_reason}")
}

/// Build an interactive Ramflux `reply.surface` card (`Warning` + `KeyValue` +
/// `ActionGroup` with `Approve` / `primary` and `Reject` / `danger` buttons)
/// for a Sylvode `approval.requested` event.
///
/// Never embeds `action_token` in blocks, actions, or `fallback_text`, and
/// never uses Ramflux's internal `Approval` host slot.
#[must_use]
pub(crate) fn build_approval_card_surface(
    event: &SylvodeEventFrame,
) -> (UnsolicitedSurfaceSpec, BTreeMap<String, String>) {
    let surface_id = format!("sv-approval-{}", sanitize_identifier(&event.id, 48));
    let surface_id = truncate_chars(&surface_id, MAX_SURFACE_ID_CHARS);

    let subject_obj = event.subject.as_object();
    let title = subject_obj
        .and_then(|obj| first_clean_text(obj, &["title", "summary"]))
        .unwrap_or_else(|| "Sylvode Approval Request".to_owned());
    let explanation = subject_obj
        .and_then(|obj| first_clean_text(obj, &["summary", "description", "title"]))
        .unwrap_or_else(|| title.clone());
    let draft_id = subject_obj.and_then(|obj| first_clean_text(obj, &["draft_id", "record_id", "id"]));

    let mut kv_items: Vec<Value> = Vec::new();
    let mut fallback_lines: Vec<String> = vec![format!("[Sylvode Approval] {title}")];
    if explanation != title {
        fallback_lines.push(explanation.clone());
    }
    if let Some(project) = event.project.as_ref() {
        let project_key = sanitize_surface_text(&project.key);
        let project_name = sanitize_surface_text(&project.name);
        let display = if !project_key.is_empty() && !project_name.is_empty() {
            format!("{project_key} ({project_name})")
        } else if !project_key.is_empty() {
            project_key
        } else {
            project_name
        };
        if !display.is_empty() {
            kv_items.push(json!({ "label": "Project", "value": display }));
            fallback_lines.push(format!("Project: {display}"));
        }
    }
    if let Some(ref draft) = draft_id {
        kv_items.push(json!({ "label": "Draft", "value": draft }));
        fallback_lines.push(format!("Draft: {draft}"));
    }
    if let Some(actor) = event.actor.as_ref() {
        let actor_label = if !actor.name.trim().is_empty() {
            sanitize_surface_text(&actor.name)
        } else {
            sanitize_surface_text(&actor.id)
        };
        if !actor_label.is_empty() {
            kv_items.push(json!({ "label": "Requested by", "value": actor_label }));
            fallback_lines.push(format!("Requested by: {actor_label}"));
        }
    }
    fallback_lines.push(format!("Actions: {BUTTON_ID_APPROVE} / {BUTTON_ID_REJECT}"));

    let mut blocks = vec![SurfaceBlock {
        id: "sv-approval-header".to_owned(),
        kind: "Warning".to_owned(),
        data: json!({
            "title": title,
            "text": explanation,
        }),
    }];
    if !kv_items.is_empty() {
        blocks.push(SurfaceBlock {
            id: "sv-approval-meta".to_owned(),
            kind: "KeyValue".to_owned(),
            data: json!({ "items": kv_items }),
        });
    }
    blocks.push(SurfaceBlock {
        id: "sv-approval-actions".to_owned(),
        kind: "ActionGroup".to_owned(),
        data: json!({
            "actions": [
                { "id": BUTTON_ID_APPROVE, "label": BUTTON_ID_APPROVE, "variant": "primary" },
                { "id": BUTTON_ID_REJECT, "label": BUTTON_ID_REJECT, "variant": "danger" }
            ]
        }),
    });

    let actions = vec![
        SurfaceAction {
            id: BUTTON_ID_APPROVE.to_owned(),
            label: BUTTON_ID_APPROVE.to_owned(),
            risk: Some("low".to_owned()),
            disabled_reason: None,
        },
        SurfaceAction {
            id: BUTTON_ID_REJECT.to_owned(),
            label: BUTTON_ID_REJECT.to_owned(),
            risk: Some("high".to_owned()),
            disabled_reason: None,
        },
    ];

    let mut action_map = BTreeMap::new();
    action_map.insert(BUTTON_ID_APPROVE.to_owned(), DELEGATED_ACTION_APPROVE_DRAFT.to_owned());
    action_map.insert(BUTTON_ID_REJECT.to_owned(), DELEGATED_ACTION_REJECT_DRAFT.to_owned());

    (
        UnsolicitedSurfaceSpec {
            surface_id,
            blocks,
            actions,
            fallback_text: fallback_lines.join("\n"),
        },
        action_map,
    )
}

enum ClaimActionResult {
    NotFound,
    AlreadyInFlight,
    UnknownAction,
    Claimed {
        client: Arc<SylvodeStreamClient>,
        event_id: String,
        action_token: Zeroizing<String>,
        sv_action: String,
    },
}

fn claim_pending_action(conversation_id: &str, surface_id: &str, action_id: &str) -> ClaimActionResult {
    let key = PendingKey {
        conversation_id: conversation_id.to_owned(),
        surface_id: surface_id.to_owned(),
    };
    let mut registry = PENDING_APPROVALS.lock();
    registry.prune_expired(Instant::now());
    let Some(entry) = registry.entries.get_mut(&key) else {
        return ClaimActionResult::NotFound;
    };
    if entry.in_flight {
        return ClaimActionResult::AlreadyInFlight;
    }
    let resolved = entry.action_map.get(action_id).cloned().or_else(|| {
        entry
            .action_map
            .iter()
            .find(|(candidate_id, _)| candidate_id.eq_ignore_ascii_case(action_id.trim()))
            .map(|(_, mapped)| mapped.clone())
    });
    let Some(sv_action) = resolved else {
        return ClaimActionResult::UnknownAction;
    };
    entry.in_flight = true;
    ClaimActionResult::Claimed {
        client: Arc::clone(&entry.client),
        event_id: entry.event_id.clone(),
        action_token: entry.action_token.clone(),
        sv_action,
    }
}

/// Intercept an inbound Ramflux `inbound.surface_action` if it targets a pending
/// Sylvode delegated approval card.
///
/// Returns `true` when the action was handled (or deduplicated) by the Sylvode
/// bridge and should not be forwarded to the LLM chat loop; returns `false` for
/// all non-Sylvode surfaces.
pub(crate) fn handle_surface_action(channel: &RamfluxChannel, action: &SurfaceActionInbound) -> bool {
    let claimed = claim_pending_action(&action.conversation_id, &action.surface_id, &action.action_id);
    match claimed {
        ClaimActionResult::NotFound => false,
        ClaimActionResult::AlreadyInFlight => {
            tracing::debug!(
                conversation_id = %action.conversation_id,
                surface_id = %action.surface_id,
                action_id = %action.action_id,
                "ignoring duplicate click on in-flight sylvode approval card"
            );
            true
        }
        ClaimActionResult::UnknownAction => {
            tracing::warn!(
                conversation_id = %action.conversation_id,
                surface_id = %action.surface_id,
                action_id = %action.action_id,
                "ignoring unknown action_id on sylvode approval card"
            );
            true
        }
        ClaimActionResult::Claimed {
            client,
            event_id,
            action_token,
            sv_action,
        } => {
            let payload = extract_optional_action_payload(&action.values);
            let channel = channel.clone();
            let conversation_id = action.conversation_id.clone();
            let surface_id = action.surface_id.clone();
            tokio::spawn(Box::pin(async move {
                let notice = execute_claimed_action(
                    client,
                    &conversation_id,
                    &surface_id,
                    &event_id,
                    action_token,
                    &sv_action,
                    payload,
                )
                .await;
                let _ = channel.start_unsolicited(&conversation_id, &notice, None);
            }));
            true
        }
    }
}

async fn execute_claimed_action(
    client: Arc<SylvodeStreamClient>,
    conversation_id: &str,
    surface_id: &str,
    event_id: &str,
    action_token: Zeroizing<String>,
    sv_action: &str,
    payload: Option<Value>,
) -> String {
    let key = PendingKey {
        conversation_id: conversation_id.to_owned(),
        surface_id: surface_id.to_owned(),
    };
    let idempotency_key = build_idempotency_key(event_id, sv_action);
    let request = DelegatedActionRequest {
        action_token: action_token.as_str().to_owned(),
        action: sv_action.to_owned(),
        payload,
    };

    match client.execute_delegated_action(&idempotency_key, &request).await {
        Ok(resp) => {
            PENDING_APPROVALS.lock().remove(&key);
            tracing::info!(
                conversation_id = %conversation_id,
                surface_id = %surface_id,
                event_id = %event_id,
                action = %sv_action,
                status_code = resp.status_code,
                "sylvode delegated action succeeded"
            );
            format!("Sylvode action `{sv_action}` completed (HTTP {}).", resp.status_code)
        }
        Err(error) => {
            if let Some(http_err) = error.downcast_ref::<DelegatedActionHttpError>() {
                if http_err.is_terminal_client_error() {
                    PENDING_APPROVALS.lock().remove(&key);
                    tracing::warn!(
                        conversation_id = %conversation_id,
                        surface_id = %surface_id,
                        event_id = %event_id,
                        action = %sv_action,
                        status_code = http_err.status_code,
                        "sylvode delegated action rejected with terminal client status"
                    );
                    return format!(
                        "Sylvode action `{sv_action}` was rejected (HTTP {}).",
                        http_err.status_code
                    );
                }
                if let Some(entry) = PENDING_APPROVALS.lock().entries.get_mut(&key) {
                    entry.in_flight = false;
                }
                tracing::warn!(
                    conversation_id = %conversation_id,
                    surface_id = %surface_id,
                    event_id = %event_id,
                    action = %sv_action,
                    status_code = http_err.status_code,
                    "sylvode delegated action failed with retryable status"
                );
                return format!(
                    "Sylvode action `{sv_action}` failed temporarily (HTTP {}); please retry.",
                    http_err.status_code
                );
            }
            if let Some(entry) = PENDING_APPROVALS.lock().entries.get_mut(&key) {
                entry.in_flight = false;
            }
            tracing::warn!(
                conversation_id = %conversation_id,
                surface_id = %surface_id,
                event_id = %event_id,
                action = %sv_action,
                "sylvode delegated action request failed; kept pending for retry"
            );
            format!("Sylvode action `{sv_action}` could not reach server; please retry.")
        }
    }
}

fn build_idempotency_key(event_id: &str, sv_action: &str) -> String {
    format!(
        "prx-sv-{}-{}",
        sanitize_identifier(event_id, 64),
        sanitize_identifier(sv_action, 32)
    )
}

fn extract_optional_action_payload(values: &Value) -> Option<Value> {
    let obj = values.as_object()?;
    let mut out = Map::new();
    for field in ["comment", "reason", "input", "target_state"] {
        if let Some(raw) = obj.get(field).and_then(Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                out.insert(field.to_owned(), json!(trimmed));
            }
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn first_clean_text(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(raw) = obj.get(*key).and_then(Value::as_str) {
            let cleaned = sanitize_surface_text(raw);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }
    None
}

fn sanitize_identifier(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .take(max_chars)
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "item".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn sanitize_surface_text(raw: &str) -> String {
    let collapsed = raw
        .replace('<', "(")
        .replace('>', ")")
        .replace("://", " - ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&collapsed, MAX_TEXT_FIELD_CHARS)
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    raw.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::ramflux::surface_schema;
    use crate::channels::rich::{SurfaceOp, SurfaceReply};
    use crate::config::{RamfluxConfig, SylvodeConnectorConfig, SylvodeStreamMode};
    use crate::webhook::sylvode_stream::{SPEC_DELEGATED_EVENT_V2, SylvodeActorRef, SylvodeProjectRef};
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    fn sample_approval_event(event_id: &str) -> SylvodeEventFrame {
        SylvodeEventFrame {
            spec: SPEC_DELEGATED_EVENT_V2.to_owned(),
            id: event_id.to_owned(),
            event_type: "approval.requested".to_owned(),
            occurred_at: "2026-12-07T14:00:00Z".to_owned(),
            workspace_id: "22222222-2222-4222-8222-222222222222".to_owned(),
            bot_id: None,
            user_id: Some("33333333-3333-4333-8333-333333333333".to_owned()),
            project: Some(SylvodeProjectRef {
                id: "11111111-1111-4111-8111-111111111111".to_owned(),
                key: "SV".to_owned(),
                name: "Sylvode".to_owned(),
            }),
            actor: Some(SylvodeActorRef {
                id: "44444444-4444-4444-8444-444444444444".to_owned(),
                name: "Alice".to_owned(),
            }),
            subject: json!({
                "draft_id": "draft-99",
                "title": "Approve Production Deploy <script>ignored</script>",
                "summary": "Promote v0.9.5 release artifact"
            }),
            action_token: Some("sva1.super_secret_action_token".to_owned()),
            extra: BTreeMap::new(),
        }
    }

    async fn read_request(stream: &mut tokio::net::TcpStream) -> (String, BTreeMap<String, String>, String) {
        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();
        reader
            .read_line(&mut request_line)
            .await
            .expect("test: read request line");
        let mut headers = BTreeMap::new();
        let mut content_length = 0usize;
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).await.expect("test: read header");
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().to_owned();
                if key == "content-length" {
                    content_length = val.parse::<usize>().unwrap_or(0).min(64 * 1024);
                }
                headers.insert(key, val);
            }
        }
        let mut body = vec![0_u8; content_length];
        if content_length > 0 {
            reader.read_exact(&mut body).await.expect("test: read body");
        }
        (
            request_line.trim().to_owned(),
            headers,
            String::from_utf8(body).expect("test: utf-8 body"),
        )
    }

    #[test]
    fn approval_card_uses_button_actions_passes_schema_validation_and_never_leaks_action_token() {
        let event = sample_approval_event("evt-card-1");
        let (spec, action_map) = build_approval_card_surface(&event);

        assert_eq!(
            action_map.get(BUTTON_ID_APPROVE).map(String::as_str),
            Some(DELEGATED_ACTION_APPROVE_DRAFT)
        );
        assert_eq!(
            action_map.get(BUTTON_ID_REJECT).map(String::as_str),
            Some(DELEGATED_ACTION_REJECT_DRAFT)
        );
        assert!(
            spec.blocks.iter().all(|block| block.kind != "Approval"),
            "external SV approval must not bind Ramflux Approval host slot"
        );
        assert!(
            spec.blocks.iter().any(|block| block.kind == "ActionGroup"),
            "card must include interactive ActionGroup block"
        );

        let serialized = serde_json::to_string(&spec.blocks).expect("test: serialize blocks");
        assert!(!serialized.contains("sva1.super_secret_action_token"));
        assert!(!spec.fallback_text.contains("sva1.super_secret_action_token"));

        let rf_cfg = RamfluxConfig::default();
        let reply = SurfaceReply {
            conversation_id: "conv-1".to_owned(),
            turn_id: "turn-1".to_owned(),
            op: SurfaceOp::Create,
            surface_id: spec.surface_id,
            version: 1,
            base_hash: None,
            blocks: Some(spec.blocks),
            actions: Some(spec.actions),
            ops: None,
            block_id: None,
            text_delta: None,
            is_final: Some(true),
            fallback_text: Some(spec.fallback_text),
        };
        surface_schema::validate(&reply, &rf_cfg.surface_limits, &rf_cfg.allowed_block_types)
            .expect("test: approval card must pass Ramflux surface_schema::validate");
    }

    #[tokio::test]
    async fn claimed_surface_action_executes_strict_sv_contract_and_handles_retry_and_dedup() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("test: bind loopback");
        let addr = listener.local_addr().expect("test: local addr");
        let captured: Arc<Mutex<Vec<(String, BTreeMap<String, String>, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_srv = Arc::clone(&captured);

        let server = tokio::spawn(async move {
            // Request 1: transient 503 -> should keep pending entry for retry with same Idempotency-Key.
            let (mut s1, _) = listener.accept().await.expect("test: accept 1");
            let r1 = read_request(&mut s1).await;
            captured_srv.lock().await.push(r1);
            s1.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
                .await
                .expect("test: write 503");
            drop(s1);

            // Request 2: retry succeeds with 200 OK -> consumes pending entry.
            let (mut s2, _) = listener.accept().await.expect("test: accept 2");
            let r2 = read_request(&mut s2).await;
            captured_srv.lock().await.push(r2);
            let body = r#"{"ok":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            s2.write_all(resp.as_bytes()).await.expect("test: write 200");
        });

        let dir = tempfile::TempDir::new().expect("test: temp dir");
        let cfg = SylvodeConnectorConfig {
            enabled: true,
            connector_id: "bridge-test".to_owned(),
            base_url: Some(format!("http://{addr}")),
            token: None,
            refresh_token: None,
            oauth_client_id: None,
            oauth_resource: None,
            mode: SylvodeStreamMode::OAuth,
            mcp_surface: "mcp_http".to_owned(),
            ca_cert_path: None,
            types: vec!["approval.requested".to_owned()],
            project_id: None,
            project_key: None,
            project_routes: BTreeMap::new(),
            ramflux_channel: None,
            ramflux_conversation_id: Some("conv-bridge-test".to_owned()),
        };
        let client = Arc::new(
            SylvodeStreamClient::new(cfg, "sva_bridge_token", SylvodeCursorStore::new(dir.path()))
                .expect("test: stream client"),
        );

        let event = sample_approval_event("evt-bridge-unique-42");
        let (spec, action_map) = build_approval_card_surface(&event);
        let key = PendingKey {
            conversation_id: "conv-bridge-test".to_owned(),
            surface_id: spec.surface_id.clone(),
        };
        PENDING_APPROVALS.lock().insert(
            key.clone(),
            PendingDelegatedApproval {
                client: Arc::clone(&client),
                event_id: event.id.clone(),
                action_token: Zeroizing::new("sva1.super_secret_action_token".to_owned()),
                action_map,
                created_at: Instant::now(),
                in_flight: false,
            },
        );

        // First claim -> marks in_flight, duplicate click while in-flight is deduplicated.
        let first = claim_pending_action("conv-bridge-test", &spec.surface_id, BUTTON_ID_APPROVE);
        assert!(matches!(
            claim_pending_action("conv-bridge-test", &spec.surface_id, BUTTON_ID_APPROVE),
            ClaimActionResult::AlreadyInFlight
        ));

        let ClaimActionResult::Claimed {
            client: c1,
            event_id: e1,
            action_token: t1,
            sv_action: a1,
        } = first
        else {
            panic!("expected Claimed result");
        };
        let notice1 = execute_claimed_action(
            c1,
            "conv-bridge-test",
            &spec.surface_id,
            &e1,
            t1,
            &a1,
            Some(json!({ "comment": "Approved from RF" })),
        )
        .await;
        assert!(notice1.contains("503"), "expected 503 retryable notice, got: {notice1}");

        // Second claim after 503 succeeds and removes entry.
        let second = claim_pending_action("conv-bridge-test", &spec.surface_id, BUTTON_ID_APPROVE);
        let ClaimActionResult::Claimed {
            client: c2,
            event_id: e2,
            action_token: t2,
            sv_action: a2,
        } = second
        else {
            panic!("expected retry Claimed after 503");
        };
        let notice2 = execute_claimed_action(
            c2,
            "conv-bridge-test",
            &spec.surface_id,
            &e2,
            t2,
            &a2,
            Some(json!({ "comment": "Approved from RF" })),
        )
        .await;
        assert!(notice2.contains("200"), "expected 200 success notice, got: {notice2}");
        assert!(matches!(
            claim_pending_action("conv-bridge-test", &spec.surface_id, BUTTON_ID_APPROVE),
            ClaimActionResult::NotFound
        ));

        server.await.expect("test: server join");
        let reqs = captured.lock().await;
        assert_eq!(reqs.len(), 2);
        let first_req = reqs.first().expect("test: req 1");
        let second_req = reqs.get(1).expect("test: req 2");
        assert_eq!(first_req.0, "POST /api/v1/oauth/actions/execute HTTP/1.1");
        assert_eq!(
            first_req.1.get("authorization").map(String::as_str),
            Some("Bearer sva_bridge_token")
        );
        assert_eq!(
            first_req.1.get("idempotency-key"),
            second_req.1.get("idempotency-key"),
            "retry must reuse deterministic Idempotency-Key"
        );
        let body_json: Value = serde_json::from_str(&second_req.2).expect("test: parse json");
        let obj = body_json.as_object().expect("test: json object");
        assert_eq!(obj.len(), 3);
        assert_eq!(
            obj.get("action_token").and_then(Value::as_str),
            Some("sva1.super_secret_action_token")
        );
        assert_eq!(obj.get("action").and_then(Value::as_str), Some("approve_draft"));
        assert_eq!(
            obj.get("payload")
                .and_then(|v| v.get("comment"))
                .and_then(Value::as_str),
            Some("Approved from RF")
        );
    }
}
