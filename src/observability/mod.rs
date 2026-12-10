//! Runtime observability subsystem: observer factory, URL userinfo redaction gate, and awareness mirroring.

pub mod awareness;
pub mod causal_event;
pub mod chat_metrics;
mod contracts;
pub mod labels;
pub mod log;
pub mod multi;
pub mod noop;
pub mod otel;
pub mod prometheus;
mod sinks;
pub mod traits;
pub mod verbose;

pub use self::contracts::{Observer, ObserverEvent, ObserverMetric};
pub use self::otel::OtlpObserver as OtelObserver;
pub use self::prometheus::ScrapeMetricsObserver as PrometheusObserver;
pub use self::sinks::{DiscardObserver as NoopObserver, StructuredTracingObserver as LogObserver};

use crate::config::ObservabilityConfig;
use std::borrow::Cow;

const DEFAULT_OTLP_ENDPOINT: &str = "http://localhost:4318";

/// Build the configured telemetry sink wrapped in [`RedactingObserver`] so URL userinfo
/// never reaches backend logs, Prometheus series, OpenTelemetry spans, or [`awareness::AwarenessHub`].
#[must_use]
pub fn create_observer(settings: &ObservabilityConfig) -> std::boxed::Box<dyn Observer> {
    std::boxed::Box::new(RedactingObserver {
        inner: instantiate_sink(settings),
        awareness: awareness::AwarenessObserver::global(),
    })
}

fn instantiate_sink(settings: &ObservabilityConfig) -> Box<dyn Observer> {
    let kind = settings.backend.as_str();
    if kind == "log" {
        return Box::new(LogObserver::new());
    }
    if kind == "prometheus" {
        return match PrometheusObserver::try_new() {
            Ok(prom_sink) => Box::new(prom_sink),
            Err(err) => {
                tracing::error!("Prometheus observer initialization failed ({err}); using noop sink");
                std::boxed::Box::new(NoopObserver)
            }
        };
    }
    if matches!(kind, "otel" | "opentelemetry" | "otlp") {
        let raw_endpoint = settings.otel_endpoint.as_deref();
        let svc_name = settings.otel_service_name.as_deref();
        return match OtelObserver::new(raw_endpoint, svc_name) {
            Ok(otel_sink) => {
                let safe_endpoint =
                    crate::providers::redact_endpoint_userinfo(raw_endpoint.unwrap_or(DEFAULT_OTLP_ENDPOINT));
                tracing::info!(endpoint = %safe_endpoint, "initialized OpenTelemetry observer backend");
                Box::new(otel_sink)
            }
            Err(err) => {
                tracing::error!("OpenTelemetry observer initialization failed ({err}); using noop sink");
                std::boxed::Box::new(NoopObserver)
            }
        };
    }
    if !matches!(kind, "none" | "noop") {
        tracing::warn!(backend = %settings.backend, "unrecognized observability backend configured; using noop sink");
    }
    std::boxed::Box::new(NoopObserver)
}

/// Ingress redaction and awareness-mirroring wrapper placed in front of every [`Observer`].
struct RedactingObserver {
    inner: Box<dyn Observer>,
    awareness: awareness::AwarenessObserver,
}

impl Observer for RedactingObserver {
    fn record_event(&self, event: &ObserverEvent) {
        if let Some(scrubbed) = redacted_event(event) {
            self.inner.record_event(&scrubbed);
            self.awareness.record_event(&scrubbed);
        } else {
            self.inner.record_event(event);
            self.awareness.record_event(event);
        }
    }

    fn record_metric(&self, metric: &ObserverMetric) {
        self.inner.record_metric(metric);
        self.awareness.record_metric(metric);
    }

    fn flush(&self) {
        self.inner.flush();
        self.awareness.flush();
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self.inner.as_any()
    }
}

fn carries_userinfo(text: &str) -> bool {
    matches!(crate::providers::redact_endpoint_userinfo(text), Cow::Owned(_))
}

fn redact_in_place(text: &mut String) {
    if let Cow::Owned(redacted) = crate::providers::redact_endpoint_userinfo(text) {
        *text = redacted;
    }
}

const fn label_texts(event: &mut ObserverEvent) -> [Option<&mut String>; 2] {
    match event {
        ObserverEvent::AgentStart { provider, .. }
        | ObserverEvent::LlmRequest { provider, .. }
        | ObserverEvent::AgentEnd { provider, .. } => [Some(provider), None],
        ObserverEvent::LlmResponse {
            provider,
            error_message,
            ..
        } => [Some(provider), error_message.as_mut()],
        ObserverEvent::Error { message, .. } => [Some(message), None],
        _ => [None, None],
    }
}

pub(super) fn redacted_event(event: &ObserverEvent) -> Option<ObserverEvent> {
    let dirty = match event {
        ObserverEvent::AgentStart { provider, .. }
        | ObserverEvent::LlmRequest { provider, .. }
        | ObserverEvent::AgentEnd { provider, .. } => carries_userinfo(provider),
        ObserverEvent::LlmResponse {
            provider,
            error_message,
            ..
        } => carries_userinfo(provider) || error_message.as_deref().is_some_and(carries_userinfo),
        ObserverEvent::Error { message, .. } => carries_userinfo(message),
        _ => false,
    };
    if !dirty {
        return None;
    }
    let mut redacted = event.clone();
    for text in label_texts(&mut redacted).into_iter().flatten() {
        redact_in_place(text);
    }
    Some(redacted)
}

#[cfg(all(test, not(doctest)))]
mod factory_tests;
