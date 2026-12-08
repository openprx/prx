//! Non-blocking [`Observer`] bridge forwarding redacted LLM outcomes and provider errors
//! into [`AwarenessHub`] without touching provider implementations (`AWARE-03`, `AW-T05`).

use super::hub::AwarenessHub;
use super::scope::{AwarenessEntityScope, sanitize_awareness_text, sanitize_optional_text};
use super::types::{AwarenessPublishInput, CircuitBreakerState, ProviderStateSnapshot, RedactedOperationalState};
use crate::observability::traits::{Observer, ObserverEvent, ObserverMetric};
use std::any::Any;
use std::sync::Arc;

/// Forwards [`ObserverEvent::LlmResponse`] and [`ObserverEvent::Error`] into an [`AwarenessHub`],
/// automatically redacting URL userinfo and secrets while attaching live circuit-breaker state.
#[derive(Clone)]
pub struct AwarenessObserver {
    hub: Arc<AwarenessHub>,
    workspace_id: Option<Arc<str>>,
}

impl Default for AwarenessObserver {
    fn default() -> Self {
        Self::global()
    }
}

impl AwarenessObserver {
    /// Construct an observer backed by [`AwarenessHub::global`].
    #[must_use]
    pub fn global() -> Self {
        Self {
            hub: Arc::clone(AwarenessHub::global()),
            workspace_id: None,
        }
    }

    /// Construct an observer backed by an explicit [`AwarenessHub`] (for isolated tests or custom state).
    #[must_use]
    pub const fn new(hub: Arc<AwarenessHub>) -> Self {
        Self {
            hub,
            workspace_id: None,
        }
    }

    /// Stamp emitted provider snapshots with an explicit workspace identifier.
    #[must_use]
    pub fn with_workspace_id(mut self, workspace_id: impl Into<Arc<str>>) -> Self {
        self.workspace_id = Some(workspace_id.into());
        self
    }

    fn resolve_circuit_info(raw_label: &str, sanitized_label: &str) -> (CircuitBreakerState, Option<u64>, u32) {
        for (key, row) in crate::providers::circuit_breaker::snapshot() {
            let key_sanitized = sanitize_awareness_text(&crate::providers::redact_endpoint_userinfo(&key));
            if key == raw_label || key == sanitized_label || key_sanitized == sanitized_label {
                let state = match row.state {
                    "open" => CircuitBreakerState::Open,
                    "half_open" => CircuitBreakerState::HalfOpen,
                    _ => CircuitBreakerState::Closed,
                };
                return (state, row.retry_in_ms, row.consecutive_failures);
            }
        }
        (CircuitBreakerState::Closed, None, 0)
    }

    fn looks_rate_limited(message: Option<&str>) -> bool {
        let Some(msg) = message else {
            return false;
        };
        let lower = msg.to_ascii_lowercase();
        lower.contains("429")
            || lower.contains("rate limit")
            || lower.contains("rate_limit")
            || lower.contains("rate-limit")
            || lower.contains("too many requests")
    }
}

impl Observer for AwarenessObserver {
    fn record_event(&self, event: &ObserverEvent) {
        match event {
            ObserverEvent::LlmResponse {
                provider,
                model,
                duration,
                success,
                error_message,
            } => {
                let redacted_provider = crate::providers::redact_endpoint_userinfo(provider);
                let sanitized_provider = sanitize_awareness_text(&redacted_provider);
                if sanitized_provider.is_empty() {
                    return;
                }
                let sanitized_model = sanitize_awareness_text(model);
                let (circuit_state, retry_in_ms, cb_failures) =
                    Self::resolve_circuit_info(provider, &sanitized_provider);
                let entity_id = format!("provider:{sanitized_provider}");
                let prev_failures = self
                    .hub
                    .provider_snapshot(&entity_id)
                    .map_or(0, |prev| prev.consecutive_failures);
                let consecutive_failures = if *success {
                    0
                } else if cb_failures > 0 {
                    cb_failures
                } else {
                    prev_failures.saturating_add(1)
                };
                let rate_limited = !*success && Self::looks_rate_limited(error_message.as_deref());
                let error_class = if *success {
                    None
                } else {
                    sanitize_optional_text(error_message.as_deref()).or_else(|| Some("llm_error".to_owned()))
                };
                let latency_ms = Some(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX));
                let snap = ProviderStateSnapshot {
                    provider: sanitized_provider,
                    model: sanitized_model,
                    circuit_state,
                    available: circuit_state != CircuitBreakerState::Open,
                    last_outcome_ok: Some(*success),
                    latency_ms,
                    rate_limited,
                    retry_in_ms,
                    consecutive_failures,
                    error_class,
                };
                let scope = AwarenessEntityScope::system_global(self.workspace_id.clone());
                self.hub.publish(
                    AwarenessPublishInput::new("observer", entity_id, scope, RedactedOperationalState::Provider(snap))
                        .without_coalesce(),
                );
            }
            ObserverEvent::Error { component, message } => {
                let redacted_comp = crate::providers::redact_endpoint_userinfo(component);
                let sanitized_comp = sanitize_awareness_text(&redacted_comp);
                if sanitized_comp.is_empty() {
                    return;
                }
                let entity_id = format!("provider:{sanitized_comp}");
                let existing = self.hub.provider_snapshot(&entity_id);
                let (circuit_state, retry_in_ms, cb_failures) = Self::resolve_circuit_info(component, &sanitized_comp);
                let consecutive_failures = if cb_failures > 0 {
                    cb_failures
                } else {
                    existing
                        .as_ref()
                        .map_or(1, |prev| prev.consecutive_failures.saturating_add(1))
                };
                let model = existing.map_or_else(|| "unknown".to_owned(), |prev| prev.model);
                let rate_limited = Self::looks_rate_limited(Some(message.as_str()));
                let snap = ProviderStateSnapshot {
                    provider: sanitized_comp,
                    model,
                    circuit_state,
                    available: circuit_state != CircuitBreakerState::Open,
                    last_outcome_ok: Some(false),
                    latency_ms: None,
                    rate_limited,
                    retry_in_ms,
                    consecutive_failures,
                    error_class: sanitize_optional_text(Some(message.as_str()))
                        .or_else(|| Some("observer_error".to_owned())),
                };
                let scope = AwarenessEntityScope::system_global(self.workspace_id.clone());
                self.hub.publish(
                    AwarenessPublishInput::new("observer", entity_id, scope, RedactedOperationalState::Provider(snap))
                        .without_coalesce(),
                );
            }
            _ => {}
        }
    }

    fn record_metric(&self, _metric: &ObserverMetric) {}

    fn name(&self) -> &str {
        "awareness"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
