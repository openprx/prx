#![cfg(test)]
//! Unit tests for OpenTelemetry attribute bounding, secret redaction, and unreachable-collector resilience.

use super::*;
use crate::config::schema::decision_engine::BackendKind;
use crate::observability::causal_event::{CausalEvent, CausalEventFields, CausalEventKind, CausalLineage};
use crate::observability::labels::UNLISTED_MODEL;
use std::time::Duration;

fn build_fixture_otel() -> OtelObserver {
    OtelObserver::new(Some("http://127.0.0.1:19998"), Some("prx_service"))
        .expect("test: OTel observer initializes against syntactically valid endpoint")
}

#[test]
fn causal_and_error_attributes_enforce_cardinality_and_secret_redaction() {
    let sample = CausalEvent {
        kind: CausalEventKind::PredictionFailed,
        lineage: CausalLineage {
            workspace_id: "ws-probe".into(),
            session_key: Some("SESSION-PROBE-99".into()),
            ..CausalLineage::default()
        },
        fields: CausalEventFields {
            backend: Some(BackendKind::CompatibleHttp),
            configured_model: Some("UNLISTED-CUSTOM-MODEL-88".into()),
            error_class: Some("transport"),
            ..CausalEventFields::default()
        },
    };

    let metric_attrs = format!("{:?}", causal_metric_attributes(&sample));
    assert!(!metric_attrs.contains("SESSION-PROBE-99"), "{metric_attrs}");
    assert!(!metric_attrs.contains("ws-probe"), "{metric_attrs}");
    assert!(!metric_attrs.contains("UNLISTED-CUSTOM"), "{metric_attrs}");

    let span_attrs = format!("{:?}", causal_span_attributes(&sample));
    assert!(span_attrs.contains("SESSION-PROBE-99"), "{span_attrs}");
    assert!(!span_attrs.contains("UNLISTED-CUSTOM-MODEL-88"), "{span_attrs}");
    assert!(span_attrs.contains(UNLISTED_MODEL), "{span_attrs}");

    let sink = build_fixture_otel();
    let credential = "sk-ant-api03-OTELREDACTprobe0123456789abcdefghijklmnop";
    let (err_kvs, err_status) = sink.scrubbed_error_attrs("provider", &format!("upstream fault {credential}"));
    let combined = format!("{err_kvs:?} {err_status}");
    assert!(!combined.contains("OTELREDACT"), "{combined}");

    for idx in 0..(COMPONENT_LABEL_CAP + 6) {
        let _ = sink.scrubbed_error_attrs(&format!("comp-{idx}"), "fault");
    }
    let (overflow_kvs, _) = sink.scrubbed_error_attrs("comp-beyond-cap", "fault");
    assert!(format!("{overflow_kvs:?}").contains("\"other\""), "{overflow_kvs:?}");
}

#[test]
fn observer_records_events_metrics_and_flushes_cleanly_without_live_collector() {
    let sink = build_fixture_otel();
    assert_eq!(sink.name(), "otel");

    for ev in [
        ObserverEvent::AgentStart {
            provider: "openrouter".to_owned(),
            model: "claude-sonnet".to_owned(),
        },
        ObserverEvent::LlmRequest {
            provider: "openrouter".to_owned(),
            model: "claude-sonnet".to_owned(),
            messages_count: 2,
        },
        ObserverEvent::LlmResponse {
            provider: "openrouter".to_owned(),
            model: "claude-sonnet".to_owned(),
            duration: Duration::from_millis(140),
            success: true,
            error_message: None,
        },
        ObserverEvent::LlmResponse {
            provider: "openrouter".to_owned(),
            model: "missing".to_owned(),
            duration: Duration::ZERO,
            success: false,
            error_message: Some("404".to_owned()),
        },
        ObserverEvent::ToolCallStart {
            tool: "shell".to_owned(),
        },
        ObserverEvent::ToolCall {
            tool: "shell".to_owned(),
            duration: Duration::from_millis(9),
            success: true,
        },
        ObserverEvent::ToolCall {
            tool: "file_read".to_owned(),
            duration: Duration::from_millis(3),
            success: false,
        },
        ObserverEvent::ToolBatch {
            batch_size: 2,
            concurrency_window: 2,
        },
        ObserverEvent::TurnComplete,
        ObserverEvent::ChannelMessage {
            channel: "telegram".to_owned(),
            direction: "inbound".to_owned(),
        },
        ObserverEvent::HeartbeatTick,
        ObserverEvent::Error {
            component: "provider".to_owned(),
            message: "connection refused".to_owned(),
        },
        ObserverEvent::AgentEnd {
            provider: "openrouter".to_owned(),
            model: "claude-sonnet".to_owned(),
            duration: Duration::from_millis(210),
            tokens_used: Some(96),
            cost_usd: Some(0.0012),
        },
        ObserverEvent::AgentEnd {
            provider: "openrouter".to_owned(),
            model: "claude-sonnet".to_owned(),
            duration: Duration::ZERO,
            tokens_used: None,
            cost_usd: None,
        },
    ] {
        sink.record_event(&ev);
    }

    for met in [
        ObserverMetric::RequestLatency(Duration::from_millis(75)),
        ObserverMetric::RequestLatency(Duration::ZERO),
        ObserverMetric::TokensUsed(320),
        ObserverMetric::TokensUsed(0),
        ObserverMetric::ActiveSessions(2),
        ObserverMetric::QueueDepth(7),
    ] {
        sink.record_metric(&met);
    }

    sink.flush();
    sink.flush();
}
