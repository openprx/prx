//! Core runtime telemetry event, scalar sample, and sink trait definitions.

use crate::observability::causal_event::CausalEvent;
use std::any::Any;
use std::time::Duration;

/// Structured lifecycle signal emitted across turns, provider calls, tools, and channels.
///
/// Payloads intentionally exclude raw prompts, completions, and credentials.
#[derive(Debug, Clone)]
pub enum ObserverEvent {
    /// Session turn orchestration began against the named provider and model.
    AgentStart { provider: String, model: String },
    /// Outbound model invocation is about to dispatch.
    LlmRequest {
        provider: String,
        model: String,
        messages_count: usize,
    },
    /// Model invocation finished with elapsed latency and outcome metadata.
    LlmResponse {
        provider: String,
        model: String,
        duration: Duration,
        success: bool,
        error_message: Option<String>,
    },
    /// Session turn finished with optional aggregate token and USD totals.
    AgentEnd {
        provider: String,
        model: String,
        duration: Duration,
        tokens_used: Option<u64>,
        cost_usd: Option<f64>,
    },
    /// Tool execution is starting.
    ToolCallStart { tool: String },
    /// Tool execution finished with elapsed latency and boolean status.
    ToolCall {
        tool: String,
        duration: Duration,
        success: bool,
    },
    /// Concurrent read-only tool batch completed.
    ToolBatch {
        batch_size: usize,
        concurrency_window: usize,
    },
    /// Final assistant response for the turn is complete.
    TurnComplete,
    /// Inbound or outbound message crossed a messaging channel adapter.
    ChannelMessage { channel: String, direction: String },
    /// Periodic runtime keep-alive tick fired.
    HeartbeatTick,
    /// Sanitized operational error reported by a named runtime subsystem.
    Error { component: String, message: String },
    /// Causal decision-plane telemetry event.
    Causal(Box<CausalEvent>),
}

/// Scalar gauge or distribution sample recorded alongside discrete events.
#[derive(Debug, Clone)]
pub enum ObserverMetric {
    /// End-to-end request duration sample.
    RequestLatency(Duration),
    /// Token count consumed by a completed model call.
    TokensUsed(u64),
    /// Live concurrent session gauge value.
    ActiveSessions(u64),
    /// Pending message queue depth gauge value.
    QueueDepth(u64),
}

/// Non-blocking telemetry sink shared across async runtime tasks.
pub trait Observer: Send + Sync + 'static {
    /// Ingest a discrete runtime lifecycle event.
    fn record_event(&self, signal: &ObserverEvent);

    /// Ingest a scalar runtime metric sample.
    fn record_metric(&self, sample: &ObserverMetric);

    /// Drain any buffered telemetry to the underlying transport during shutdown.
    fn flush(&self) {}

    /// Short backend identifier (`"noop"`, `"log"`, `"prometheus"`, `"otel"`, etc.).
    fn name(&self) -> &str;

    /// Type-erased handle allowing concrete backend downcasting (for example `/metrics`).
    fn as_any(&self) -> &dyn Any;
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;

    #[derive(Default)]
    struct RecordingProbe {
        seen_events: Mutex<usize>,
        seen_metrics: Mutex<usize>,
    }

    impl Observer for RecordingProbe {
        fn record_event(&self, _signal: &ObserverEvent) {
            *self.seen_events.lock() += 1;
        }

        fn record_metric(&self, _sample: &ObserverMetric) {
            *self.seen_metrics.lock() += 1;
        }

        fn name(&self) -> &str {
            "recording-probe"
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[test]
    fn custom_observer_ingests_signals_flushes_and_downcasts() {
        let sink = RecordingProbe::default();
        sink.record_event(&ObserverEvent::HeartbeatTick);
        sink.record_event(&ObserverEvent::Error {
            component: "gateway".to_owned(),
            message: "connection closed".to_owned(),
        });
        sink.record_metric(&ObserverMetric::TokensUsed(128));
        sink.flush();

        assert_eq!(*sink.seen_events.lock(), 2);
        assert_eq!(*sink.seen_metrics.lock(), 1);
        assert_eq!(sink.name(), "recording-probe");
        assert!(sink.as_any().downcast_ref::<RecordingProbe>().is_some());
    }

    #[test]
    fn event_and_metric_variants_support_cloning() {
        let original_ev = ObserverEvent::ToolCall {
            tool: "file_read".to_owned(),
            duration: Duration::from_millis(14),
            success: true,
        };
        let original_met = ObserverMetric::RequestLatency(Duration::from_millis(9));
        let copy_ev = original_ev.clone();
        let copy_met = original_met.clone();

        assert!(matches!(original_ev, ObserverEvent::ToolCall { success: true, .. }));
        assert!(matches!(copy_ev, ObserverEvent::ToolCall { success: true, .. }));
        assert!(matches!(original_met, ObserverMetric::RequestLatency(_)));
        assert!(matches!(copy_met, ObserverMetric::RequestLatency(_)));
    }
}
