#![cfg(test)]
//! Unit tests for `create_observer` backend routing, downcast transparency, and URL userinfo redaction.

use super::*;
use parking_lot::Mutex;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

struct BufferSink(Arc<Mutex<Vec<u8>>>);

impl Write for BufferSink {
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(chunk);
        Ok(chunk.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn factory_routes_known_aliases_and_falls_back_to_noop_on_unknown_names() {
    for (requested, expected_name) in [
        ("none", "noop"),
        ("noop", "noop"),
        ("log", "log"),
        ("prometheus", "prometheus"),
        ("", "noop"),
        ("unsupported_sink_name", "noop"),
    ] {
        let settings = ObservabilityConfig {
            backend: requested.to_owned(),
            ..ObservabilityConfig::default()
        };
        assert_eq!(
            create_observer(&settings).name(),
            expected_name,
            "backend '{requested}' should resolve to '{expected_name}'"
        );
    }

    for otel_alias in ["otel", "opentelemetry", "otlp"] {
        let settings = ObservabilityConfig {
            backend: otel_alias.to_owned(),
            otel_endpoint: Some("http://127.0.0.1:19997".to_owned()),
            otel_service_name: Some("prx_service".to_owned()),
        };
        assert_eq!(create_observer(&settings).name(), "otel");
    }
}

#[test]
fn redacting_wrapper_preserves_backend_downcast_for_prometheus_scrape_endpoint() {
    let obs = create_observer(&ObservabilityConfig {
        backend: "prometheus".to_owned(),
        ..ObservabilityConfig::default()
    });
    assert!(
        obs.as_any().downcast_ref::<PrometheusObserver>().is_some(),
        "gateway /metrics requires concrete PrometheusObserver downcast through RedactingObserver"
    );
}

#[test]
fn factory_observer_strips_url_userinfo_from_provider_labels_and_errors() {
    let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let writer_buf = Arc::clone(&buf);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || BufferSink(Arc::clone(&writer_buf)))
        .finish();

    let obs = create_observer(&ObservabilityConfig {
        backend: "log".to_owned(),
        ..ObservabilityConfig::default()
    });

    tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        obs.record_event(&ObserverEvent::LlmRequest {
            provider: "custom:http://prx_user:SECRET-CRED-77@127.0.0.1:1/v1".to_owned(),
            model: "probe-model".to_owned(),
            messages_count: 1,
        });
        obs.record_event(&ObserverEvent::LlmResponse {
            provider: "custom:http://prx_user:SECRET-CRED-77@127.0.0.1:1/v1".to_owned(),
            model: "probe-model".to_owned(),
            duration: Duration::from_millis(2),
            success: false,
            error_message: Some("upstream custom:http://prx_user:SECRET-CRED-77@127.0.0.1:1/v1 failed".to_owned()),
        });
    });

    let output = String::from_utf8_lossy(&buf.lock()).into_owned();
    assert!(output.contains("llm.request"), "captured log was empty: {output}");
    assert!(output.contains("custom:http://[redacted]@127.0.0.1:1/v1"), "{output}");
    assert!(
        !output.contains("SECRET-CRED-77"),
        "credential leaked into log: {output}"
    );

    crate::providers::label_redaction_tests::assert_every_url_redacted("observer", &|raw| {
        let ev = ObserverEvent::Error {
            component: "probe".to_owned(),
            message: raw.to_owned(),
        };
        format!("{:?}", redacted_event(&ev).unwrap_or(ev))
    });
}
