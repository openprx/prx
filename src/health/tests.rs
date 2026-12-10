//! Unit tests for component health transitions, readiness semantics, and error sanitization.

use super::sanitize::PUBLIC_SUMMARY_CHAR_BUDGET;
use super::store::evaluate_freshness_map;
use super::*;
use chrono::Utc;
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

fn isolated_key(tag: &str) -> String {
    format!("{tag}-{}", Uuid::new_v4())
}

fn fixture_record(state: ComponentState, required: bool, fresh: bool) -> ComponentHealth {
    let stamp = Utc::now().to_rfc3339();
    ComponentHealth {
        state,
        status: state.status_token().to_owned(),
        owner: "fixture-owner".to_owned(),
        required,
        freshness_ttl_seconds: 30,
        fresh,
        updated_at: stamp.clone(),
        last_ok: (state == ComponentState::Ready).then_some(stamp),
        last_error: None,
        restart_count: 0,
        activity: None,
        advisory: false,
    }
}

fn stalled_listener_fixture(required: bool) -> ComponentHealth {
    let mut rec = fixture_record(ComponentState::Degraded, required, true);
    rec.owner = "channels".to_owned();
    rec.last_error = Some("listener stalled: no receive activity for 240s".to_owned());
    rec.activity = Some(ComponentActivity {
        liveness: "bounded",
        idle_seconds: 240,
        stall_threshold_seconds: Some(135),
        stalled: true,
        last_inbound_seconds_ago: Some(1802),
        last_outbound_seconds_ago: Some(1801),
        last_upstream_seconds_ago: Some(240),
    });
    rec
}

#[test]
fn state_transitions_and_restart_counters_persist_across_reregistration() {
    let key = isolated_key("lifecycle");
    mark_component_error(&key, "initial fault");

    let errored = snapshot();
    let rec_err = errored.components.get(&key).expect("test: errored record exists");
    assert_eq!(rec_err.state, ComponentState::Failed);
    assert_eq!(rec_err.status, "error");
    assert_eq!(rec_err.last_error.as_deref(), Some("initial fault"));

    mark_component_ok(&key);
    bump_component_restart(&key);
    bump_component_restart(&key);

    register_component(
        &key,
        "updated-owner",
        false,
        Duration::from_secs(60),
        ComponentState::Ready,
    );
    let recovered = snapshot();
    let rec_ok = recovered.components.get(&key).expect("test: recovered record exists");
    assert_eq!(rec_ok.state, ComponentState::Ready);
    assert_eq!(rec_ok.status, "ok");
    assert!(rec_ok.last_error.is_none());
    assert!(rec_ok.last_ok.is_some());
    assert_eq!(rec_ok.restart_count, 2);
    assert_eq!(rec_ok.owner, "updated-owner");
    assert_eq!(rec_ok.freshness_ttl_seconds, 60);
}

#[test]
fn snapshot_json_embeds_component_fields_and_prompt_cache_telemetry() {
    use crate::agent::prompt_cache_metrics::{RoundTrip, Series, record_round_trip};

    let key = isolated_key("json-view");
    mark_component_ok(&key);

    record_round_trip(RoundTrip {
        series: Series::for_turn(None, &crate::agent::turn_request::ToolLoopMemory::none()),
        provider: "health-cache-probe",
        model: "probe-model",
        system_prompt_sha256: None,
        tools_sha256: "tools",
        usage: &crate::llm::route_decision::TokenUsage::default(),
    });

    let serialized = snapshot_json();
    let entry = serialized
        .get("components")
        .and_then(|map| map.get(&key))
        .expect("test: component JSON object present");
    assert_eq!(entry.get("state").and_then(serde_json::Value::as_str), Some("ready"));
    assert_eq!(entry.get("status").and_then(serde_json::Value::as_str), Some("ok"));
    assert!(entry.get("updated_at").and_then(serde_json::Value::as_str).is_some());
    assert!(entry.get("last_ok").and_then(serde_json::Value::as_str).is_some());
    assert!(
        serialized
            .get("uptime_seconds")
            .and_then(serde_json::Value::as_u64)
            .is_some()
    );
    assert_eq!(
        serialized.pointer("/prompt_cache/health-cache-probe~1probe-model/requests_total"),
        Some(&serde_json::json!(1))
    );
}

#[test]
fn readiness_blocks_on_disabled_required_optional_failures_and_stale_signals() {
    let disabled_snap = HealthSnapshot {
        pid: 1,
        updated_at: Utc::now().to_rfc3339(),
        uptime_seconds: 5,
        components: BTreeMap::from([(
            "req-off".to_owned(),
            fixture_record(ComponentState::Disabled, true, true),
        )]),
    };
    let disabled_verdict = readiness_from_snapshot(&disabled_snap);
    assert!(!disabled_verdict.ready);
    assert_eq!(disabled_verdict.ready_components, 0);

    let optional_fail_snap = HealthSnapshot {
        pid: 1,
        updated_at: Utc::now().to_rfc3339(),
        uptime_seconds: 5,
        components: BTreeMap::from([
            ("req-ok".to_owned(), fixture_record(ComponentState::Ready, true, true)),
            (
                "opt-fail".to_owned(),
                fixture_record(ComponentState::Failed, false, true),
            ),
        ]),
    };
    let optional_fail_verdict = readiness_from_snapshot(&optional_fail_snap);
    assert!(!optional_fail_verdict.ready);
    assert_eq!(optional_fail_verdict.issues.len(), 1);
    assert_eq!(
        optional_fail_verdict.issues.first().map(|i| i.component.as_str()),
        Some("opt-fail")
    );

    let reference = Utc::now();
    let mut stale = fixture_record(ComponentState::Ready, true, true);
    stale.freshness_ttl_seconds = 1;
    stale.updated_at = (reference - chrono::Duration::seconds(3)).to_rfc3339();
    let mut stale_map = BTreeMap::from([("stale-comp".to_owned(), stale)]);
    evaluate_freshness_map(&mut stale_map, reference);
    assert_eq!(
        stale_map.get("stale-comp").map(|c| c.state),
        Some(ComponentState::Degraded)
    );
    let stale_verdict = readiness_from_snapshot(&HealthSnapshot {
        pid: 1,
        updated_at: reference.to_rfc3339(),
        uptime_seconds: 5,
        components: stale_map,
    });
    assert!(!stale_verdict.ready);
}

#[test]
fn stalled_listener_stays_observable_without_tripping_readiness_while_failed_still_blocks() {
    let stalled_optional = HealthSnapshot {
        pid: 1,
        updated_at: Utc::now().to_rfc3339(),
        uptime_seconds: 10,
        components: BTreeMap::from([
            ("core".to_owned(), fixture_record(ComponentState::Ready, true, true)),
            ("channel:telegram".to_owned(), stalled_listener_fixture(false)),
        ]),
    };
    let verdict_opt = readiness_from_snapshot(&stalled_optional);
    assert!(verdict_opt.ready);
    assert_eq!(verdict_opt.status, "ready");
    assert!(verdict_opt.issues.is_empty());

    let stalled_required = HealthSnapshot {
        pid: 1,
        updated_at: Utc::now().to_rfc3339(),
        uptime_seconds: 10,
        components: BTreeMap::from([("channel:telegram".to_owned(), stalled_listener_fixture(true))]),
    };
    let verdict_req = readiness_from_snapshot(&stalled_required);
    assert!(verdict_req.ready);
    assert_eq!(verdict_req.required_components, 1);
    assert_eq!(verdict_req.ready_components, 1);

    let mut failed_with_stall = stalled_listener_fixture(false);
    failed_with_stall.state = ComponentState::Failed;
    failed_with_stall.status = "error".to_owned();
    let failed_snap = HealthSnapshot {
        pid: 1,
        updated_at: Utc::now().to_rfc3339(),
        uptime_seconds: 10,
        components: BTreeMap::from([
            ("core".to_owned(), fixture_record(ComponentState::Ready, true, true)),
            ("channel:telegram".to_owned(), failed_with_stall),
        ]),
    };
    let verdict_failed = readiness_from_snapshot(&failed_snap);
    assert!(!verdict_failed.ready);
    assert_eq!(verdict_failed.issues.len(), 1);
}

#[test]
fn error_scrubber_redacts_secrets_and_retains_trailing_root_cause() {
    let secret_key = isolated_key("scrub-secret");
    let credential = "sk-live-secret-token-value-12345";
    mark_component_error(
        &secret_key,
        format!("upstream rejected {credential}: {}", "z".repeat(450)),
    );

    let view = snapshot_json();
    let scrubbed = view
        .get("components")
        .and_then(|map| map.get(&secret_key))
        .and_then(|comp| comp.get("last_error"))
        .and_then(serde_json::Value::as_str)
        .expect("test: scrubbed last_error present");
    assert!(!scrubbed.contains(credential), "credential must be redacted");
    assert!(scrubbed.chars().count() <= PUBLIC_SUMMARY_CHAR_BUDGET);

    let chain_key = isolated_key("scrub-chain");
    let long_chain = format!(
        "generation reload aborted: gateway preparation failed: {}: bind 0.0.0.0:3000: address already in use (os error 48)",
        "loading listener config fragment and tls chain ".repeat(5)
    );
    mark_component_error(&chain_key, long_chain);

    let chain_view = snapshot_json();
    let clipped = chain_view
        .get("components")
        .and_then(|map| map.get(&chain_key))
        .and_then(|comp| comp.get("last_error"))
        .and_then(serde_json::Value::as_str)
        .expect("test: clipped chain present");
    assert!(clipped.chars().count() <= PUBLIC_SUMMARY_CHAR_BUDGET);
    assert!(clipped.starts_with("generation reload aborted"));
    assert!(clipped.ends_with("address already in use (os error 48)"));
}
