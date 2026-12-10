//! Built-in lightweight observer implementations: discard, structured tracing, stderr progress, and fan-out.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use super::contracts::{Observer, ObserverEvent, ObserverMetric};
use crate::config::schema::decision_engine::{BackendKind, BackendLocality};
use crate::observability::causal_event::{CircuitState, IncompleteReason, ServedLabel};
use std::any::Any;
use std::time::Duration;
use tracing::info;

fn millis_saturated(elapsed: &Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// Silent observer sink that drops every event and metric with zero allocation.
#[derive(Debug, Clone, Copy, Default)]
pub struct DiscardObserver;

impl Observer for DiscardObserver {
    #[inline]
    fn record_event(&self, _signal: &ObserverEvent) {}

    #[inline]
    fn record_metric(&self, _sample: &ObserverMetric) {}

    fn name(&self) -> &str {
        "noop"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Interactive CLI progress observer emitting compact `>` / `<` trace markers on stderr.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProgressStderrObserver;

impl ProgressStderrObserver {
    /// Construct a new stderr progress observer.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Observer for ProgressStderrObserver {
    fn record_event(&self, signal: &ObserverEvent) {
        match signal {
            ObserverEvent::LlmRequest {
                provider,
                model,
                messages_count,
            } => {
                eprintln!("> Thinking");
                eprintln!("> Send (provider={provider}, model={model}, messages={messages_count})");
            }
            ObserverEvent::LlmResponse { duration, success, .. } => {
                let elapsed_ms = millis_saturated(duration);
                eprintln!("< Receive (success={success}, duration_ms={elapsed_ms})");
            }
            ObserverEvent::ToolCallStart { tool } => {
                eprintln!("> Tool {tool}");
            }
            ObserverEvent::ToolCall {
                tool,
                duration,
                success,
            } => {
                let elapsed_ms = millis_saturated(duration);
                eprintln!("< Tool {tool} (success={success}, duration_ms={elapsed_ms})");
            }
            ObserverEvent::ToolBatch {
                batch_size,
                concurrency_window,
            } => {
                eprintln!("< ToolBatch size={batch_size} window={concurrency_window}");
            }
            ObserverEvent::TurnComplete => {
                eprintln!("< Complete");
            }
            ObserverEvent::AgentStart { .. }
            | ObserverEvent::AgentEnd { .. }
            | ObserverEvent::ChannelMessage { .. }
            | ObserverEvent::HeartbeatTick
            | ObserverEvent::Error { .. }
            | ObserverEvent::Causal(_) => {}
        }
    }

    #[inline]
    fn record_metric(&self, _sample: &ObserverMetric) {}

    fn name(&self) -> &str {
        "verbose"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Composite observer broadcasting every event, metric, and flush across child sinks.
pub struct FanoutObserver {
    sinks: Vec<Box<dyn Observer>>,
}

impl FanoutObserver {
    /// Wrap an ordered list of child observers into a single fan-out dispatcher.
    #[must_use]
    pub fn new(sinks: Vec<Box<dyn Observer>>) -> Self {
        Self { sinks }
    }
}

impl Observer for FanoutObserver {
    fn record_event(&self, signal: &ObserverEvent) {
        for target in &self.sinks {
            target.record_event(signal);
        }
    }

    fn record_metric(&self, sample: &ObserverMetric) {
        for target in &self.sinks {
            target.record_metric(sample);
        }
    }

    fn flush(&self) {
        for target in &self.sinks {
            target.flush();
        }
    }

    fn name(&self) -> &str {
        "multi"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `tracing`-backed observer emitting structured key-value records at `INFO` level.
#[derive(Debug, Clone, Copy, Default)]
pub struct StructuredTracingObserver;

impl StructuredTracingObserver {
    /// Construct a new `tracing` log observer.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Observer for StructuredTracingObserver {
    fn record_event(&self, signal: &ObserverEvent) {
        match signal {
            ObserverEvent::AgentStart { provider, model } => {
                info!(provider = %provider, model = %model, "agent.start");
            }
            ObserverEvent::LlmRequest {
                provider,
                model,
                messages_count,
            } => {
                info!(
                    provider = %provider,
                    model = %model,
                    messages_count = *messages_count,
                    "llm.request"
                );
            }
            ObserverEvent::LlmResponse {
                provider,
                model,
                duration,
                success,
                error_message,
            } => {
                let elapsed_ms = millis_saturated(duration);
                info!(
                    provider = %provider,
                    model = %model,
                    duration_ms = elapsed_ms,
                    success = *success,
                    error = ?error_message,
                    "llm.response"
                );
            }
            ObserverEvent::AgentEnd {
                provider,
                model,
                duration,
                tokens_used,
                cost_usd,
            } => {
                let elapsed_ms = millis_saturated(duration);
                info!(
                    provider = %provider,
                    model = %model,
                    duration_ms = elapsed_ms,
                    tokens = ?tokens_used,
                    cost_usd = ?cost_usd,
                    "agent.end"
                );
            }
            ObserverEvent::ToolCallStart { tool } => {
                info!(tool = %tool, "tool.start");
            }
            ObserverEvent::ToolCall {
                tool,
                duration,
                success,
            } => {
                let elapsed_ms = millis_saturated(duration);
                info!(tool = %tool, duration_ms = elapsed_ms, success = *success, "tool.call");
            }
            ObserverEvent::ToolBatch {
                batch_size,
                concurrency_window,
            } => {
                info!(
                    batch_size = *batch_size,
                    concurrency_window = *concurrency_window,
                    "tool.batch"
                );
            }
            ObserverEvent::TurnComplete => {
                info!("turn.complete");
            }
            ObserverEvent::ChannelMessage { channel, direction } => {
                info!(channel = %channel, direction = %direction, "channel.message");
            }
            ObserverEvent::HeartbeatTick => {
                info!("heartbeat.tick");
            }
            ObserverEvent::Error { component, message } => {
                info!(component = %component, error = %message, "error");
            }
            ObserverEvent::Causal(causal) => {
                let trace_ctx = &causal.lineage;
                let attrs = &causal.fields;
                info!(
                    workspace = %trace_ctx.workspace_id,
                    owner = ?trace_ctx.owner_id.as_deref(),
                    session = ?trace_ctx.session_key.as_deref(),
                    run = ?trace_ctx.run_id.as_deref(),
                    task = ?trace_ctx.task_id.as_deref(),
                    source_event = ?trace_ctx.source_event_id.as_deref(),
                    causation_event = ?trace_ctx.causation_event_id.as_deref(),
                    decision = ?trace_ctx.decision_id.as_deref(),
                    backend = ?attrs.backend.map(BackendKind::as_str),
                    locality = ?attrs.locality.map(BackendLocality::as_str),
                    to_backend = ?attrs.to_backend.map(BackendKind::as_str),
                    class = ?attrs.error_class,
                    rule = ?attrs.error_rule,
                    circuit = ?attrs.circuit.map(CircuitState::as_str),
                    served = ?attrs.served.map(ServedLabel::as_str),
                    incomplete = ?attrs.incomplete.map(IncompleteReason::as_str),
                    latency_ms = ?attrs.latency_ms,
                    "{}",
                    causal.kind.as_str()
                );
            }
        }
    }

    fn record_metric(&self, sample: &ObserverMetric) {
        match sample {
            ObserverMetric::RequestLatency(elapsed) => {
                info!(latency_ms = millis_saturated(elapsed), "metric.request_latency");
            }
            ObserverMetric::TokensUsed(count) => {
                info!(tokens = *count, "metric.tokens_used");
            }
            ObserverMetric::ActiveSessions(active) => {
                info!(sessions = *active, "metric.active_sessions");
            }
            ObserverMetric::QueueDepth(pending) => {
                info!(depth = *pending, "metric.queue_depth");
            }
        }
    }

    fn name(&self) -> &str {
        "log"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TallySink {
        ev_hits: Arc<AtomicUsize>,
        met_hits: Arc<AtomicUsize>,
        flush_hits: Arc<AtomicUsize>,
    }

    impl Observer for TallySink {
        fn record_event(&self, _signal: &ObserverEvent) {
            self.ev_hits.fetch_add(1, Ordering::Relaxed);
        }

        fn record_metric(&self, _sample: &ObserverMetric) {
            self.met_hits.fetch_add(1, Ordering::Relaxed);
        }

        fn flush(&self) {
            self.flush_hits.fetch_add(1, Ordering::Relaxed);
        }

        fn name(&self) -> &str {
            "tally"
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn sample_events() -> Vec<ObserverEvent> {
        vec![
            ObserverEvent::AgentStart {
                provider: "openai".to_owned(),
                model: "gpt-4o".to_owned(),
            },
            ObserverEvent::LlmRequest {
                provider: "openai".to_owned(),
                model: "gpt-4o".to_owned(),
                messages_count: 2,
            },
            ObserverEvent::LlmResponse {
                provider: "openai".to_owned(),
                model: "gpt-4o".to_owned(),
                duration: Duration::from_millis(25),
                success: true,
                error_message: None,
            },
            ObserverEvent::ToolCallStart {
                tool: "file_read".to_owned(),
            },
            ObserverEvent::ToolCall {
                tool: "file_read".to_owned(),
                duration: Duration::from_millis(4),
                success: true,
            },
            ObserverEvent::ToolBatch {
                batch_size: 3,
                concurrency_window: 3,
            },
            ObserverEvent::TurnComplete,
            ObserverEvent::ChannelMessage {
                channel: "cli".to_owned(),
                direction: "inbound".to_owned(),
            },
            ObserverEvent::HeartbeatTick,
            ObserverEvent::Error {
                component: "runtime".to_owned(),
                message: "transient".to_owned(),
            },
            ObserverEvent::AgentEnd {
                provider: "openai".to_owned(),
                model: "gpt-4o".to_owned(),
                duration: Duration::from_millis(30),
                tokens_used: Some(64),
                cost_usd: Some(0.001),
            },
        ]
    }

    fn sample_metrics() -> Vec<ObserverMetric> {
        vec![
            ObserverMetric::RequestLatency(Duration::from_millis(40)),
            ObserverMetric::TokensUsed(512),
            ObserverMetric::ActiveSessions(2),
            ObserverMetric::QueueDepth(0),
        ]
    }

    #[test]
    fn discard_verbose_and_tracing_sinks_handle_every_signal_and_metric() {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_test_writer()
            .finish();
        let sinks: [&dyn Observer; 3] = [
            &DiscardObserver,
            &ProgressStderrObserver::new(),
            &StructuredTracingObserver::new(),
        ];
        assert_eq!(sinks[0].name(), "noop");
        assert_eq!(sinks[1].name(), "verbose");
        assert_eq!(sinks[2].name(), "log");

        tracing::subscriber::with_default(subscriber, || {
            for sink in sinks {
                for ev in sample_events() {
                    sink.record_event(&ev);
                }
                for met in sample_metrics() {
                    sink.record_metric(&met);
                }
                sink.flush();
            }
        });
    }

    #[test]
    fn fanout_observer_forwards_events_metrics_and_flushes_to_all_children() {
        let empty = FanoutObserver::new(Vec::new());
        assert_eq!(empty.name(), "multi");
        empty.record_event(&ObserverEvent::HeartbeatTick);
        empty.record_metric(&ObserverMetric::TokensUsed(1));
        empty.flush();

        let ev_a = Arc::new(AtomicUsize::new(0));
        let met_a = Arc::new(AtomicUsize::new(0));
        let fl_a = Arc::new(AtomicUsize::new(0));
        let ev_b = Arc::new(AtomicUsize::new(0));
        let met_b = Arc::new(AtomicUsize::new(0));
        let fl_b = Arc::new(AtomicUsize::new(0));

        let mux = FanoutObserver::new(vec![
            Box::new(TallySink {
                ev_hits: Arc::clone(&ev_a),
                met_hits: Arc::clone(&met_a),
                flush_hits: Arc::clone(&fl_a),
            }),
            Box::new(TallySink {
                ev_hits: Arc::clone(&ev_b),
                met_hits: Arc::clone(&met_b),
                flush_hits: Arc::clone(&fl_b),
            }),
        ]);

        mux.record_event(&ObserverEvent::HeartbeatTick);
        mux.record_event(&ObserverEvent::TurnComplete);
        mux.record_metric(&ObserverMetric::ActiveSessions(4));
        mux.flush();

        assert_eq!(ev_a.load(Ordering::Relaxed), 2);
        assert_eq!(ev_b.load(Ordering::Relaxed), 2);
        assert_eq!(met_a.load(Ordering::Relaxed), 1);
        assert_eq!(met_b.load(Ordering::Relaxed), 1);
        assert_eq!(fl_a.load(Ordering::Relaxed), 1);
        assert_eq!(fl_b.load(Ordering::Relaxed), 1);
    }
}
