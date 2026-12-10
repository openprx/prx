//! Bounded-cardinality Prometheus registry and `/metrics` text encoder.

use super::contracts::ObserverEvent as Ev;
use super::labels::{
    BoundedLabel, COMPONENT_LABEL_CAP, channel_label, direction_label, model_label, provider_label, tool_label,
};
use super::traits::{Observer, ObserverEvent, ObserverMetric};
use prometheus::{
    Encoder, GaugeVec, Histogram, HistogramOpts, HistogramVec, IntCounter, IntCounterVec, IntGauge, Opts, Registry,
    TextEncoder, core::Collector, proto::MetricFamily,
};
use std::any::Any;
use std::time::Duration;

const PROM_BACKEND_ID: &str = "prometheus";
const PROVIDER_MODEL_DIMS: [&str; 2] = ["provider", "model"];
const TOOL_OUTCOME_DIMS: [&str; 2] = ["tool", "success"];
const CHANNEL_DIR_DIMS: [&str; 2] = ["channel", "direction"];
const COMPONENT_DIMS: [&str; 1] = ["component"];
const TOOL_DIMS: [&str; 1] = ["tool"];

fn build_counter_vec(metric_id: &str, help: &str, dims: &[&str]) -> anyhow::Result<IntCounterVec> {
    IntCounterVec::new(Opts::new(metric_id, help), dims)
        .map_err(|err| anyhow::anyhow!("prometheus counter vec {metric_id}: {err}"))
}

fn build_scalar_counter(metric_id: &str, help: &str) -> anyhow::Result<IntCounter> {
    IntCounter::new(metric_id, help).map_err(|err| anyhow::anyhow!("prometheus counter {metric_id}: {err}"))
}

fn build_hist_vec(metric_id: &str, help: &str, bounds: &[f64], dims: &[&str]) -> anyhow::Result<HistogramVec> {
    HistogramVec::new(HistogramOpts::new(metric_id, help).buckets(bounds.to_vec()), dims)
        .map_err(|err| anyhow::anyhow!("prometheus histogram vec {metric_id}: {err}"))
}

fn build_scalar_hist(metric_id: &str, help: &str, bounds: &[f64]) -> anyhow::Result<Histogram> {
    Histogram::with_opts(HistogramOpts::new(metric_id, help).buckets(bounds.to_vec()))
        .map_err(|err| anyhow::anyhow!("prometheus histogram {metric_id}: {err}"))
}

fn build_scalar_gauge_vec(metric_id: &str, help: &str) -> anyhow::Result<GaugeVec> {
    GaugeVec::new(Opts::new(metric_id, help), &[])
        .map_err(|err| anyhow::anyhow!("prometheus gauge vec {metric_id}: {err}"))
}

fn attach_collectors(target: &Registry, items: Vec<Box<dyn Collector>>) {
    for collector in items {
        if let Err(err) = target.register(collector) {
            tracing::warn!("prometheus collector registration skipped: {err}");
        }
    }
}

/// Prometheus telemetry sink enforcing bounded label cardinality across all series.
pub struct ScrapeMetricsObserver {
    pub(super) prom_registry: Registry,
    error_components: BoundedLabel,

    starts_counter: IntCounterVec,
    tool_invocations: IntCounterVec,
    batch_counter: IntCounter,
    batch_width_hist: Histogram,
    channel_traffic: IntCounterVec,
    tick_counter: IntCounter,
    subsystem_errors: IntCounterVec,

    turn_elapsed_hist: HistogramVec,
    tool_elapsed_hist: HistogramVec,
    latency_hist: Histogram,

    last_tokens_gauge: IntGauge,
    live_sessions_gauge: GaugeVec,
    pending_queue_gauge: GaugeVec,

    causal_decisions: IntCounterVec,
    causal_failures: IntCounterVec,
    causal_fallbacks: IntCounterVec,
    causal_circuit_transitions: IntCounterVec,
    causal_latency: HistogramVec,
    causal_outcome_delay: Histogram,
    causal_store_dropped: IntCounter,
}

/// Public alias preserving the crate-wide `PrometheusObserver` type name.
pub type PrometheusObserver = ScrapeMetricsObserver;

impl ScrapeMetricsObserver {
    /// Allocate and register every bounded runtime and causal metric family.
    pub fn try_new() -> anyhow::Result<Self> {
        let prom_registry = Registry::new();

        let starts_counter = build_counter_vec(
            "prx_agent_starts_total",
            "Count of started agent sessions",
            &PROVIDER_MODEL_DIMS,
        )?;
        let tool_invocations = build_counter_vec(
            "prx_tool_calls_total",
            "Count of completed tool invocations",
            &TOOL_OUTCOME_DIMS,
        )?;
        let batch_counter = build_scalar_counter("prx_tool_batches_total", "Count of read-only tool batches")?;
        let batch_width_hist = build_scalar_hist(
            "prx_tool_batch_size",
            "Distribution of read-only tool batch sizes",
            &[1.0, 2.0, 4.0, 8.0, 16.0, 32.0],
        )?;
        let channel_traffic = build_counter_vec(
            "prx_channel_messages_total",
            "Count of inbound and outbound channel messages",
            &CHANNEL_DIR_DIMS,
        )?;
        let tick_counter = build_scalar_counter("prx_heartbeat_ticks_total", "Count of runtime heartbeat ticks")?;
        let subsystem_errors = build_counter_vec(
            "prx_errors_total",
            "Count of operational errors by bounded component",
            &COMPONENT_DIMS,
        )?;

        let turn_elapsed_hist = build_hist_vec(
            "prx_agent_duration_seconds",
            "Elapsed seconds per agent turn",
            &[0.1, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0],
            &PROVIDER_MODEL_DIMS,
        )?;
        let tool_elapsed_hist = build_hist_vec(
            "prx_tool_duration_seconds",
            "Elapsed seconds per tool call",
            &[0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 10.0],
            &TOOL_DIMS,
        )?;
        let latency_hist = build_scalar_hist(
            "prx_request_latency_seconds",
            "Observed request latency in seconds",
            &[0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0],
        )?;

        let last_tokens_gauge = IntGauge::new("prx_tokens_used_last", "Token count reported by latest request")
            .map_err(|err| anyhow::anyhow!("prometheus gauge prx_tokens_used_last: {err}"))?;
        let live_sessions_gauge = build_scalar_gauge_vec("prx_active_sessions", "Active concurrent sessions")?;
        let pending_queue_gauge = build_scalar_gauge_vec("prx_queue_depth", "Inbound message queue depth")?;

        let causal_decisions = IntCounterVec::new(
            Opts::new("prx_causal_decisions_total", "Decisions served, by backend and source"),
            &["backend", "locality", "served_by"],
        )
        .map_err(|err| anyhow::anyhow!("prometheus metric prx_causal_decisions_total: {err}"))?;
        let causal_failures = IntCounterVec::new(
            Opts::new(
                "prx_causal_prediction_failures_total",
                "Decision attempts that failed or were not made, by backend and error class",
            ),
            &["backend", "error_class"],
        )
        .map_err(|err| anyhow::anyhow!("prometheus metric prx_causal_prediction_failures_total: {err}"))?;
        let causal_fallbacks = IntCounterVec::new(
            Opts::new("prx_causal_fallbacks_total", "Decisions that moved to the next backend"),
            &["from", "to"],
        )
        .map_err(|err| anyhow::anyhow!("prometheus metric prx_causal_fallbacks_total: {err}"))?;
        let causal_circuit_transitions = IntCounterVec::new(
            Opts::new(
                "prx_causal_circuit_transitions_total",
                "Decision backend circuit breaker transitions",
            ),
            &["backend", "state"],
        )
        .map_err(|err| anyhow::anyhow!("prometheus metric prx_causal_circuit_transitions_total: {err}"))?;
        let causal_latency = HistogramVec::new(
            HistogramOpts::new(
                "prx_causal_decision_latency_seconds",
                "Decision attempt latency in seconds",
            )
            .buckets(vec![0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5]),
            &["backend"],
        )
        .map_err(|err| anyhow::anyhow!("prometheus metric prx_causal_decision_latency_seconds: {err}"))?;
        let causal_outcome_delay = Histogram::with_opts(
            HistogramOpts::new(
                "prx_causal_outcome_delay_seconds",
                "Elapsed time from committed decision to a newly committed outcome",
            )
            .buckets(vec![0.01, 0.1, 1.0, 10.0, 60.0, 300.0, 3600.0, 86400.0]),
        )
        .map_err(|err| anyhow::anyhow!("prometheus metric prx_causal_outcome_delay_seconds: {err}"))?;
        let causal_store_dropped = IntCounter::new(
            "prx_causal_store_dropped_total",
            "Decision or outcome records the store's queue dropped",
        )
        .map_err(|err| anyhow::anyhow!("prometheus metric prx_causal_store_dropped_total: {err}"))?;

        attach_collectors(
            &prom_registry,
            vec![
                Box::new(causal_decisions.clone()),
                Box::new(causal_failures.clone()),
                Box::new(causal_fallbacks.clone()),
                Box::new(causal_circuit_transitions.clone()),
                Box::new(causal_latency.clone()),
                Box::new(causal_outcome_delay.clone()),
                Box::new(causal_store_dropped.clone()),
                Box::new(starts_counter.clone()),
                Box::new(tool_invocations.clone()),
                Box::new(batch_counter.clone()),
                Box::new(batch_width_hist.clone()),
                Box::new(channel_traffic.clone()),
                Box::new(tick_counter.clone()),
                Box::new(subsystem_errors.clone()),
                Box::new(turn_elapsed_hist.clone()),
                Box::new(tool_elapsed_hist.clone()),
                Box::new(latency_hist.clone()),
                Box::new(last_tokens_gauge.clone()),
                Box::new(live_sessions_gauge.clone()),
                Box::new(pending_queue_gauge.clone()),
            ],
        );

        let instance = Self {
            prom_registry,
            error_components: BoundedLabel::new(COMPONENT_LABEL_CAP),
            starts_counter,
            tool_invocations,
            batch_counter,
            batch_width_hist,
            channel_traffic,
            tick_counter,
            subsystem_errors,
            turn_elapsed_hist,
            tool_elapsed_hist,
            latency_hist,
            last_tokens_gauge,
            live_sessions_gauge,
            pending_queue_gauge,
            causal_decisions,
            causal_failures,
            causal_fallbacks,
            causal_circuit_transitions,
            causal_latency,
            causal_outcome_delay,
            causal_store_dropped,
        };
        Ok(instance)
    }

    /// Render this observer's own metric families into Prometheus text exposition format.
    #[must_use]
    pub fn encode(&'_ self) -> std::string::String {
        self.encode_with_extras(&[])
    }

    /// Render this observer's metric families merged with `supplemental` registries.
    #[must_use]
    pub(crate) fn encode_with_extras(&self, supplemental: &[&Registry]) -> String {
        let mut collected = self.prom_registry.gather();
        for extra_reg in supplemental {
            collected.extend(extra_reg.gather());
        }
        render_text_exposition(&collected)
    }

    fn observe_turn_end(&self, raw_prov: &str, raw_mdl: &str, elapsed: Duration, opt_toks: Option<u64>) {
        let prov = provider_label(raw_prov);
        let mdl = model_label(raw_mdl);
        self.turn_elapsed_hist
            .with_label_values(&[prov.as_str(), mdl.as_ref()])
            .observe(elapsed.as_secs_f64());
        if let Some(token_total) = opt_toks {
            self.last_tokens_gauge
                .set(i64::try_from(token_total).unwrap_or(i64::MAX));
        }
    }

    fn observe_tool_call(&self, raw_tool: &str, elapsed: Duration, ok: bool) {
        let bounded_tool = tool_label(raw_tool);
        let outcome_tag = if ok { "true" } else { "false" };
        self.tool_invocations
            .with_label_values(&[bounded_tool, outcome_tag])
            .inc();
        self.tool_elapsed_hist
            .with_label_values(&[bounded_tool])
            .observe(elapsed.as_secs_f64());
    }

    /// Record bounded decision-plane counters and histograms without high-cardinality identifiers.
    fn record_causal(&self, causal: &crate::observability::causal_event::CausalEvent) {
        use crate::config::schema::decision_engine::{BackendKind, BackendLocality};
        use crate::observability::causal_event::{CausalEventKind, CircuitState, IncompleteReason, ServedLabel};

        let attrs = &causal.fields;
        let backend_tag = attrs.backend.map_or("none", BackendKind::as_str);
        match causal.kind {
            CausalEventKind::SnapshotCreated
            | CausalEventKind::CandidatesGenerated
            | CausalEventKind::CandidateGated
            | CausalEventKind::CandidateScored
            | CausalEventKind::DecisionCommitted
            | CausalEventKind::DirectiveApplied
            | CausalEventKind::PredictionStarted => {}
            CausalEventKind::OutcomeRecorded => {
                if let Some(delay_ms) = attrs.latency_ms {
                    self.causal_outcome_delay
                        .observe(Duration::from_millis(delay_ms).as_secs_f64());
                }
            }
            CausalEventKind::PredictionSucceeded => {
                let locality_tag = attrs.locality.map_or("none", BackendLocality::as_str);
                let served_tag = attrs.served.map_or("none", ServedLabel::as_str);
                self.causal_decisions
                    .with_label_values(&[backend_tag, locality_tag, served_tag])
                    .inc();
                if let Some(elapsed_ms) = attrs.latency_ms {
                    self.causal_latency
                        .with_label_values(&[backend_tag])
                        .observe(Duration::from_millis(elapsed_ms).as_secs_f64());
                }
            }
            CausalEventKind::PredictionFailed => {
                let err_tag = attrs.error_class.unwrap_or("none");
                self.causal_failures.with_label_values(&[backend_tag, err_tag]).inc();
            }
            CausalEventKind::BackendFallback => {
                let next_tag = attrs.to_backend.map_or("none", BackendKind::as_str);
                self.causal_fallbacks.with_label_values(&[backend_tag, next_tag]).inc();
            }
            CausalEventKind::BackendCircuitOpened => {
                let state_tag = attrs.circuit.map_or("none", CircuitState::as_str);
                self.causal_circuit_transitions
                    .with_label_values(&[backend_tag, state_tag])
                    .inc();
            }
            CausalEventKind::OutcomeIncomplete => {
                if attrs.incomplete == Some(IncompleteReason::StoreDropped) {
                    self.causal_store_dropped.inc();
                }
            }
        }
    }
}

/// Render an arbitrary slice of Prometheus registries into one exposition body.
#[must_use]
pub(crate) fn encode_registries(sources: &[&Registry]) -> String {
    let mut combined = Vec::new();
    for reg in sources {
        combined.extend(reg.gather());
    }
    render_text_exposition(&combined)
}

fn render_text_exposition(families: &[MetricFamily]) -> String {
    let mut raw_bytes = Vec::new();
    if let Err(err) = TextEncoder::new().encode(families, &mut raw_bytes) {
        tracing::warn!("prometheus text encoding failed: {err}");
        return String::new();
    }
    match String::from_utf8(raw_bytes) {
        Ok(utf8_body) => utf8_body,
        Err(err) => {
            tracing::warn!("prometheus text output contained invalid UTF-8: {err}");
            String::new()
        }
    }
}

impl Observer for ScrapeMetricsObserver {
    fn record_event(&self, signal: &ObserverEvent) {
        match signal {
            Ev::AgentStart {
                provider: raw_prov,
                model: raw_mdl,
            } => {
                let prov = provider_label(raw_prov);
                let mdl = model_label(raw_mdl);
                self.starts_counter
                    .with_label_values(&[prov.as_str(), mdl.as_ref()])
                    .inc();
            }
            Ev::AgentEnd {
                provider: p,
                model: m,
                duration: d,
                tokens_used: t,
                ..
            } => self.observe_turn_end(p, m, *d, *t),
            Ev::ToolCall {
                tool: t,
                duration: d,
                success: ok,
            } => self.observe_tool_call(t, *d, *ok),
            Ev::ToolBatch { batch_size, .. } => {
                self.batch_counter.inc();
                #[allow(clippy::cast_precision_loss)]
                self.batch_width_hist.observe(*batch_size as f64);
            }
            Ev::ChannelMessage {
                channel: raw_ch,
                direction: raw_dir,
            } => {
                self.channel_traffic
                    .with_label_values(&[channel_label(raw_ch), direction_label(raw_dir)])
                    .inc();
            }
            Ev::HeartbeatTick => self.tick_counter.inc(),
            Ev::Error {
                component: raw_comp, ..
            } => {
                let bounded_comp = self.error_components.label(raw_comp);
                self.subsystem_errors.with_label_values(&[bounded_comp]).inc();
            }
            Ev::Causal(causal) => self.record_causal(causal),
            Ev::LlmRequest { .. } | Ev::LlmResponse { .. } | Ev::ToolCallStart { .. } | Ev::TurnComplete => {}
        }
    }

    fn record_metric(&self, sample: &ObserverMetric) {
        match sample {
            ObserverMetric::RequestLatency(elapsed) => {
                self.latency_hist.observe(elapsed.as_secs_f64());
            }
            ObserverMetric::TokensUsed(count) => {
                self.last_tokens_gauge.set(i64::try_from(*count).unwrap_or(i64::MAX));
            }
            ObserverMetric::ActiveSessions(count) => {
                #[allow(clippy::cast_precision_loss)]
                self.live_sessions_gauge
                    .with_label_values(&[] as &[&str])
                    .set(*count as f64);
            }
            ObserverMetric::QueueDepth(depth) => {
                #[allow(clippy::cast_precision_loss)]
                self.pending_queue_gauge
                    .with_label_values(&[] as &[&str])
                    .set(*depth as f64);
            }
        }
    }

    fn name(&'_ self) -> &'_ str {
        PROM_BACKEND_ID
    }

    fn as_any(&'_ self) -> &(dyn Any + 'static) {
        let erased: &dyn Any = self;
        erased
    }
}

#[cfg(all(test, not(doctest)))]
#[path = "prometheus_tests.rs"]
mod prometheus_tests;
