#![cfg(test)]
//! Unit tests for Prometheus metric recording, exposition encoding, and label cardinality bounds.

use super::*;
use crate::config::schema::decision_engine::{BackendKind, BackendLocality};
use crate::observability::causal_event::{
    CausalEvent, CausalEventFields, CausalEventKind, CausalLineage, CircuitState, IncompleteReason, ServedLabel,
};
use std::time::Duration;

fn count_series_in_family(sink: &PrometheusObserver, family_name: &str) -> usize {
    sink.prom_registry
        .gather()
        .iter()
        .find(|fam| fam.name() == family_name)
        .map_or(0, |fam| fam.get_metric().len())
}

#[test]
fn runtime_events_and_metrics_render_expected_prometheus_series() {
    let sink = PrometheusObserver::try_new().expect("test: build prometheus observer");
    assert_eq!(sink.name(), "prometheus");

    sink.record_event(&ObserverEvent::AgentStart {
        provider: "openrouter".to_owned(),
        model: "claude-sonnet".to_owned(),
    });
    sink.record_event(&ObserverEvent::AgentEnd {
        provider: "openrouter".to_owned(),
        model: "claude-sonnet".to_owned(),
        duration: Duration::from_millis(320),
        tokens_used: Some(150),
        cost_usd: None,
    });
    sink.record_event(&ObserverEvent::ToolCall {
        tool: "shell".to_owned(),
        duration: Duration::from_millis(12),
        success: true,
    });
    sink.record_event(&ObserverEvent::ToolCall {
        tool: "shell".to_owned(),
        duration: Duration::from_millis(8),
        success: true,
    });
    sink.record_event(&ObserverEvent::ToolCall {
        tool: "shell".to_owned(),
        duration: Duration::from_millis(6),
        success: false,
    });
    sink.record_event(&ObserverEvent::ToolBatch {
        batch_size: 4,
        concurrency_window: 4,
    });
    sink.record_event(&ObserverEvent::ChannelMessage {
        channel: "telegram".to_owned(),
        direction: "inbound".to_owned(),
    });
    for _ in 0..3 {
        sink.record_event(&ObserverEvent::HeartbeatTick);
    }
    sink.record_event(&ObserverEvent::Error {
        component: "provider".to_owned(),
        message: "rate limited".to_owned(),
    });
    sink.record_event(&ObserverEvent::Error {
        component: "provider".to_owned(),
        message: "timeout".to_owned(),
    });
    sink.record_event(&ObserverEvent::Error {
        component: "channels".to_owned(),
        message: "closed".to_owned(),
    });

    sink.record_metric(&ObserverMetric::RequestLatency(Duration::from_millis(180)));
    sink.record_metric(&ObserverMetric::TokensUsed(120));
    sink.record_metric(&ObserverMetric::TokensUsed(240));
    sink.record_metric(&ObserverMetric::ActiveSessions(2));
    sink.record_metric(&ObserverMetric::QueueDepth(9));

    let rendered = sink.encode();
    for needle in [
        "prx_agent_starts_total",
        r#"prx_tool_calls_total{success="true",tool="shell"} 2"#,
        r#"prx_tool_calls_total{success="false",tool="shell"} 1"#,
        "prx_tool_batches_total 1",
        "prx_heartbeat_ticks_total 3",
        r#"prx_errors_total{component="provider"} 2"#,
        r#"prx_errors_total{component="channels"} 1"#,
        "prx_request_latency_seconds",
        "prx_tokens_used_last 240",
    ] {
        assert!(rendered.contains(needle), "missing '{needle}' in:\n{rendered}");
    }
}

#[test]
fn causal_decision_metrics_use_only_bounded_enum_labels() {
    let sink = PrometheusObserver::try_new().expect("test: build observer");
    let sentinel_lineage = CausalLineage {
        workspace_id: "WORKSPACE-LEAK-CHECK".into(),
        session_key: Some("SESSION-LEAK-CHECK".into()),
        ..CausalLineage::default()
    };
    let base_fields = CausalEventFields {
        backend: Some(BackendKind::CompatibleHttp),
        locality: Some(BackendLocality::Loopback),
        configured_model: Some("MODEL-LEAK-CHECK".into()),
        ..CausalEventFields::default()
    };

    let push = |kind, fields| {
        sink.record_event(&ObserverEvent::Causal(Box::new(CausalEvent {
            kind,
            lineage: sentinel_lineage.clone(),
            fields,
        })));
    };

    push(CausalEventKind::PredictionStarted, base_fields.clone());
    push(
        CausalEventKind::PredictionSucceeded,
        CausalEventFields {
            served: Some(ServedLabel::Fallback),
            latency_ms: Some(35),
            ..base_fields.clone()
        },
    );
    push(
        CausalEventKind::PredictionFailed,
        CausalEventFields {
            error_class: Some("transport"),
            ..base_fields.clone()
        },
    );
    push(
        CausalEventKind::BackendFallback,
        CausalEventFields {
            to_backend: Some(BackendKind::Builtin),
            ..base_fields.clone()
        },
    );
    push(
        CausalEventKind::BackendCircuitOpened,
        CausalEventFields {
            circuit: Some(CircuitState::OpenForGeneration),
            ..base_fields
        },
    );
    push(
        CausalEventKind::OutcomeIncomplete,
        CausalEventFields {
            incomplete: Some(IncompleteReason::StoreDropped),
            ..CausalEventFields::default()
        },
    );
    push(
        CausalEventKind::OutcomeRecorded,
        CausalEventFields {
            latency_ms: Some(110),
            ..CausalEventFields::default()
        },
    );

    let exposition = sink.encode();
    for required in [
        r#"prx_causal_decisions_total{backend="compatible_http",locality="loopback",served_by="fallback"} 1"#,
        r#"prx_causal_prediction_failures_total{backend="compatible_http",error_class="transport"} 1"#,
        r#"prx_causal_fallbacks_total{from="compatible_http",to="builtin"} 1"#,
        r#"prx_causal_circuit_transitions_total{backend="compatible_http",state="open_for_generation"} 1"#,
        r#"prx_causal_decision_latency_seconds_count{backend="compatible_http"} 1"#,
        "prx_causal_store_dropped_total 1",
        "prx_causal_outcome_delay_seconds_count 1",
    ] {
        assert!(exposition.contains(required), "missing '{required}' in:\n{exposition}");
    }
    for forbidden in ["WORKSPACE-LEAK-CHECK", "SESSION-LEAK-CHECK", "MODEL-LEAK-CHECK"] {
        assert!(
            !exposition.contains(forbidden),
            "leaked '{forbidden}' into labels:\n{exposition}"
        );
    }
}

#[test]
fn free_text_providers_models_tools_channels_and_components_remain_capped() {
    let sink = PrometheusObserver::try_new().expect("test: build observer");
    for idx in 0..600 {
        sink.record_event(&ObserverEvent::AgentStart {
            provider: format!("custom:http://node-{idx}.internal/v1"),
            model: format!("ad-hoc-model-{idx}"),
        });
        sink.record_event(&ObserverEvent::AgentEnd {
            provider: format!("anthropic-custom:https://proxy-{idx}.internal/v1"),
            model: format!("ephemeral-{idx}"),
            duration: Duration::from_millis(3),
            tokens_used: None,
            cost_usd: None,
        });
        sink.record_event(&ObserverEvent::ToolCall {
            tool: format!("invented_tool_{idx}"),
            duration: Duration::from_millis(1),
            success: idx % 2 == 0,
        });
        sink.record_event(&ObserverEvent::ChannelMessage {
            channel: format!("custom-chan-{idx}"),
            direction: format!("custom-dir-{idx}"),
        });
        sink.record_event(&ObserverEvent::Error {
            component: format!("dynamic-comp-{idx}"),
            message: "err".to_owned(),
        });
    }

    sink.record_event(&ObserverEvent::AgentStart {
        provider: "OpenAI".to_owned(),
        model: "gpt-4o".to_owned(),
    });
    sink.record_event(&ObserverEvent::ToolCall {
        tool: "mcp__server__lookup".to_owned(),
        duration: Duration::from_millis(1),
        success: true,
    });
    sink.record_event(&ObserverEvent::ToolCall {
        tool: "skill__pack__exec".to_owned(),
        duration: Duration::from_millis(1),
        success: true,
    });
    sink.record_event(&ObserverEvent::ChannelMessage {
        channel: "telegram".to_owned(),
        direction: "inbound".to_owned(),
    });

    assert!(count_series_in_family(&sink, "prx_agent_starts_total") <= 4);
    assert!(count_series_in_family(&sink, "prx_agent_duration_seconds") <= 4);
    assert!(count_series_in_family(&sink, "prx_tool_calls_total") <= 8);
    assert!(count_series_in_family(&sink, "prx_tool_duration_seconds") <= 4);
    assert!(count_series_in_family(&sink, "prx_channel_messages_total") <= 4);
    assert!(count_series_in_family(&sink, "prx_errors_total") <= 40);

    let exposition = sink.encode();
    assert!(!exposition.contains("node-599"));
    assert!(!exposition.contains("ad-hoc-model-599"));
    assert!(!exposition.contains("invented_tool_"));
    assert!(exposition.contains(r#"prx_agent_starts_total{model="unlisted",provider="custom"}"#));
    assert!(exposition.contains(r#"provider="openai""#));
    assert!(exposition.contains(r#"prx_tool_calls_total{success="true",tool="mcp"} 1"#));
    assert!(exposition.contains(r#"prx_tool_calls_total{success="true",tool="skill"} 1"#));
    assert!(exposition.contains(r#"prx_channel_messages_total{channel="telegram",direction="inbound"} 1"#));
    assert!(exposition.contains(r#"prx_channel_messages_total{channel="other",direction="other"} 600"#));
}
