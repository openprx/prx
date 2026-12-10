//! Process-wide component health registry, freshness evaluation, and readiness projection.

use super::sanitize::scrub_public_error;
use super::types::{
    ComponentActivity, ComponentHealth, ComponentState, HealthSnapshot, ReadinessIssue, ReadinessReport,
};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

const FALLBACK_TTL: Duration = Duration::from_secs(300);

struct ProcessHealthTable {
    boot_instant: Instant,
    entries: Mutex<BTreeMap<String, ComponentHealth>>,
    state_event: Notify,
}

static GLOBAL_TABLE: OnceLock<ProcessHealthTable> = OnceLock::new();

fn health_table() -> &'static ProcessHealthTable {
    GLOBAL_TABLE.get_or_init(|| ProcessHealthTable {
        boot_instant: Instant::now(),
        entries: Mutex::new(BTreeMap::new()),
        state_event: Notify::new(),
    })
}

fn utc_timestamp() -> String {
    Utc::now().to_rfc3339()
}

fn default_owner_for(name: &str) -> &str {
    if name.starts_with("channel:") { "channels" } else { name }
}

fn build_entry(
    owner_name: &str,
    is_required: bool,
    ttl: Duration,
    initial_state: ComponentState,
    prior_restarts: u64,
) -> ComponentHealth {
    let stamp = utc_timestamp();
    let initial_ok = (initial_state == ComponentState::Ready).then(|| stamp.clone());
    ComponentHealth {
        state: initial_state,
        status: initial_state.status_token().to_owned(),
        owner: owner_name.to_owned(),
        required: is_required,
        freshness_ttl_seconds: ttl.as_secs().max(1),
        fresh: true,
        updated_at: stamp,
        last_ok: initial_ok,
        last_error: None,
        restart_count: prior_restarts,
        activity: None,
        advisory: false,
    }
}

/// Register or re-register a tracked component while preserving prior `restart_count`.
pub fn register_component(
    component: &str,
    owner: &str,
    required: bool,
    freshness_ttl: Duration,
    state: ComponentState,
) {
    let table = health_table();
    {
        let mut map = table.entries.lock();
        let kept_restarts = map.get(component).map_or(0, |existing| existing.restart_count);
        let record = build_entry(owner, required, freshness_ttl, state, kept_restarts);
        map.insert(component.to_owned(), record);
    }
    table.state_event.notify_one();
}

fn modify_entry<F>(component: &str, mutator: F)
where
    F: FnOnce(&mut ComponentHealth),
{
    let table = health_table();
    {
        let mut map = table.entries.lock();
        let slot = map.entry(component.to_owned()).or_insert_with(|| {
            build_entry(
                default_owner_for(component),
                false,
                FALLBACK_TTL,
                ComponentState::Starting,
                0,
            )
        });
        mutator(slot);
        slot.status = slot.state.status_token().to_owned();
        slot.fresh = true;
        slot.updated_at = utc_timestamp();
    }
    table.state_event.notify_one();
}

fn transition_entry(slot: &mut ComponentHealth, target_state: ComponentState, detail: Option<String>) {
    slot.state = target_state;
    if target_state == ComponentState::Ready {
        slot.last_ok = Some(utc_timestamp());
        slot.last_error = None;
    } else if let Some(raw_detail) = detail {
        slot.last_error = Some(scrub_public_error(&raw_detail));
    }
}

/// Publish an advisory component entry that appears in snapshots without gating readiness.
pub fn mark_component_advisory(component: &str, state: ComponentState, reason: Option<String>) {
    modify_entry(component, move |slot| {
        slot.advisory = true;
        slot.required = false;
        transition_entry(slot, state, reason);
    });
}

/// Transition `component` to [`ComponentState::Starting`].
pub fn mark_component_starting(component: &str) {
    modify_entry(component, |slot| transition_entry(slot, ComponentState::Starting, None));
}

/// Transition `component` to [`ComponentState::Ready`] and clear `last_error`.
pub fn mark_component_ok(component: &str) {
    modify_entry(component, |slot| transition_entry(slot, ComponentState::Ready, None));
}

/// Transition `component` to [`ComponentState::Failed`] with a redacted summary.
pub fn mark_component_error(component: &str, error: impl ToString) {
    let summary = error.to_string();
    modify_entry(component, move |slot| {
        transition_entry(slot, ComponentState::Failed, Some(summary));
    });
}

/// Transition `component` to [`ComponentState::Degraded`] with an observational reason.
pub fn mark_component_degraded(component: &str, reason: impl ToString) {
    let summary = reason.to_string();
    modify_entry(component, move |slot| {
        transition_entry(slot, ComponentState::Degraded, Some(summary));
    });
}

/// Update or clear the measured channel activity telemetry attached to `component`.
pub fn set_component_activity(component: &str, activity: Option<ComponentActivity>) {
    modify_entry(component, move |slot| {
        slot.activity = activity;
    });
}

/// Transition `component` to [`ComponentState::Stopping`].
pub fn mark_component_stopping(component: &str) {
    modify_entry(component, |slot| transition_entry(slot, ComponentState::Stopping, None));
}

/// Transition `component` to [`ComponentState::Stopped`].
pub fn mark_component_stopped(component: &str) {
    modify_entry(component, |slot| transition_entry(slot, ComponentState::Stopped, None));
}

/// Refresh `updated_at` and `fresh` on `component` without altering its lifecycle state.
pub fn touch_component(component: &str) {
    modify_entry(component, |_| {});
}

/// Increment `restart_count` for `component` using saturating arithmetic.
pub fn bump_component_restart(component: &str) {
    modify_entry(component, |slot| {
        slot.restart_count = slot.restart_count.saturating_add(1);
    });
}

fn within_ttl(rfc3339_stamp: &str, ttl_secs: u64, reference_time: DateTime<Utc>) -> bool {
    let Ok(parsed) = DateTime::parse_from_rfc3339(rfc3339_stamp) else {
        return false;
    };
    let elapsed_secs = reference_time
        .signed_duration_since(parsed.with_timezone(&Utc))
        .num_seconds();
    let max_age = i64::try_from(ttl_secs).unwrap_or(i64::MAX);
    elapsed_secs >= 0 && elapsed_secs <= max_age
}

pub(super) fn evaluate_freshness_map(entries: &mut BTreeMap<String, ComponentHealth>, reference_time: DateTime<Utc>) {
    for record in entries.values_mut() {
        record.fresh = within_ttl(&record.updated_at, record.freshness_ttl_seconds, reference_time);
        if record.state == ComponentState::Ready && !record.fresh && !record.advisory {
            record.state = ComponentState::Degraded;
            record.status = ComponentState::Degraded.status_token().to_owned();
            record.last_error = Some("readiness signal is stale".to_owned());
        }
    }
}

/// Capture a point-in-time [`HealthSnapshot`] with freshness evaluated at `Utc::now()`.
#[must_use]
pub fn snapshot() -> HealthSnapshot {
    let reference_time = Utc::now();
    let table = health_table();
    let mut cloned_entries = table.entries.lock().clone();
    evaluate_freshness_map(&mut cloned_entries, reference_time);

    HealthSnapshot {
        pid: std::process::id(),
        updated_at: reference_time.to_rfc3339(),
        uptime_seconds: table.boot_instant.elapsed().as_secs(),
        components: cloned_entries,
    }
}

/// Evaluate daemon readiness from a captured [`HealthSnapshot`].
///
/// Advisory entries and listeners degraded solely by an observational stall report
/// never block readiness, preventing external probes from restarting long-running work.
#[must_use]
pub fn readiness_from_snapshot(snap: &HealthSnapshot) -> ReadinessReport {
    let required_total = snap.components.values().filter(|item| item.required).count();
    let mut ready_required = 0_usize;
    let mut blocking_issues = Vec::new();

    for (component_key, item) in &snap.components {
        if item.advisory {
            continue;
        }
        if item.state == ComponentState::Ready && item.fresh {
            if item.required {
                ready_required += 1;
            }
            continue;
        }
        if !item.required && item.state == ComponentState::Disabled {
            continue;
        }
        if item.state == ComponentState::Degraded && item.activity.is_some_and(|act| act.stalled) {
            if item.required {
                ready_required += 1;
            }
            continue;
        }

        let raw_reason = item
            .last_error
            .as_deref()
            .unwrap_or_else(|| item.state.default_issue_reason());
        blocking_issues.push(ReadinessIssue {
            component: component_key.clone(),
            owner: item.owner.clone(),
            state: item.state,
            summary: scrub_public_error(raw_reason),
        });
    }

    let is_ready = required_total > 0 && ready_required == required_total && blocking_issues.is_empty();
    ReadinessReport {
        ready: is_ready,
        status: if is_ready { "ready" } else { "not_ready" },
        required_components: required_total,
        ready_components: ready_required,
        issues: blocking_issues,
    }
}

/// Capture a live snapshot and evaluate process readiness.
#[must_use]
pub fn readiness() -> ReadinessReport {
    readiness_from_snapshot(&snapshot())
}

/// Suspend until [`readiness`] reports `ready == true`.
pub async fn wait_until_ready() {
    let table = health_table();
    loop {
        let wakeup = table.state_event.notified();
        if readiness().ready {
            return;
        }
        wakeup.await;
    }
}

/// Serialize the live health snapshot enriched with rate-limit, prompt-cache,
/// and circuit-breaker telemetry for `daemon_state.json`.
#[must_use]
pub fn snapshot_json() -> serde_json::Value {
    let mut payload = serde_json::to_value(snapshot()).unwrap_or_else(|_| {
        serde_json::json!({
            "status": "error",
            "message": "failed to serialize health snapshot"
        })
    });

    if let Some(root_map) = payload.as_object_mut() {
        if let Ok(rate_limit_data) = serde_json::to_value(crate::providers::rate_limit::snapshot()) {
            root_map.insert("rate_limits".to_owned(), rate_limit_data);
        }
        root_map.insert(
            "prompt_cache".to_owned(),
            serde_json::json!(crate::agent::prompt_cache_metrics::snapshot()),
        );
        if let Ok(breaker_data) = serde_json::to_value(crate::providers::circuit_breaker::snapshot()) {
            root_map.insert("provider_circuits".to_owned(), breaker_data);
        }
    }

    payload
}
