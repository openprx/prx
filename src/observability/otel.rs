//! OpenTelemetry OTLP/HTTP trace and metric exporter backend.

use super::contracts::ObserverEvent as Ev;
use super::labels::{
    BoundedLabel, COMPONENT_LABEL_CAP, channel_label, direction_label, model_label, provider_label, tool_label,
};
use super::traits::{Observer, ObserverEvent, ObserverMetric};
use opentelemetry::metrics::{Counter, Gauge, Histogram, Meter};
use opentelemetry::trace::{Span, SpanBuilder, SpanKind, Status, Tracer};
use opentelemetry::{KeyValue, global};
use opentelemetry_otlp::{MetricExporter, SpanExporter, WithExportConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider};
use opentelemetry_sdk::trace::SdkTracerProvider;
use std::any::Any;
use std::time::{Duration, SystemTime};

const DEFAULT_OTLP_HTTP_URL: &str = "http://localhost:4318";
const DEFAULT_SERVICE_ID: &str = "prx";
const OTEL_BACKEND_ID: &str = "otel";

fn build_service_resource(service_id: &str) -> Resource {
    Resource::builder().with_service_name(service_id.to_owned()).build()
}

fn init_otlp_tracer(endpoint_url: &str, svc_name: &str) -> Result<SdkTracerProvider, String> {
    let transport = SpanExporter::builder().with_http();
    let endpoint_cfg = transport.with_endpoint(endpoint_url);
    let traces_out = match endpoint_cfg.build() {
        Ok(exp) => exp,
        Err(err) => return Err(format!("OTLP span exporter initialization failed: {err}")),
    };
    let configured = SdkTracerProvider::builder()
        .with_batch_exporter(traces_out)
        .with_resource(build_service_resource(svc_name));
    Ok(configured.build())
}

fn init_otlp_meter(endpoint_url: &str, svc_name: &str) -> Result<SdkMeterProvider, String> {
    let transport = MetricExporter::builder().with_http();
    let endpoint_cfg = transport.with_endpoint(endpoint_url);
    let metrics_out = match endpoint_cfg.build() {
        Ok(exp) => exp,
        Err(err) => return Err(format!("OTLP metric exporter initialization failed: {err}")),
    };
    let reader = PeriodicReader::builder(metrics_out).build();
    let configured = SdkMeterProvider::builder()
        .with_reader(reader)
        .with_resource(build_service_resource(svc_name));
    Ok(configured.build())
}

fn span_origin_time(elapsed: Duration) -> SystemTime {
    let now = SystemTime::now();
    now.checked_sub(elapsed).unwrap_or(now)
}

fn emit_internal_span(
    span_name: &'static str,
    started_at: Option<SystemTime>,
    attrs: Vec<KeyValue>,
    outcome: Option<Status>,
) {
    let tracer = global::tracer(DEFAULT_SERVICE_ID);
    let mut builder = SpanBuilder::from_name(span_name).with_attributes(attrs);
    builder.span_kind = Some(SpanKind::Internal);
    if let Some(origin) = started_at {
        builder = builder.with_start_time(origin);
    }
    let mut active_span = tracer.build(builder);
    if let Some(st) = outcome {
        active_span.set_status(st);
    }
    active_span.end();
}

fn register_u64_counter(meter: &Meter, id: &'static str, desc: &'static str) -> Counter<u64> {
    meter.u64_counter(id).with_description(desc).build()
}

fn register_seconds_hist(meter: &Meter, id: &'static str, desc: &'static str) -> Histogram<f64> {
    meter.f64_histogram(id).with_description(desc).with_unit("s").build()
}

/// OpenTelemetry observer exporting bounded metrics and redacted spans over OTLP/HTTP.
pub struct OtlpObserver {
    trace_handle: SdkTracerProvider,
    meter_handle: SdkMeterProvider,

    starts_counter: Counter<u64>,
    turn_elapsed_hist: Histogram<f64>,
    provider_calls: Counter<u64>,
    provider_elapsed_hist: Histogram<f64>,
    tool_invocations: Counter<u64>,
    batch_counter: Counter<u64>,
    tool_elapsed_hist: Histogram<f64>,
    channel_traffic: Counter<u64>,
    tick_counter: Counter<u64>,
    subsystem_errors: Counter<u64>,
    latency_hist: Histogram<f64>,
    token_counter: Counter<u64>,
    live_sessions_gauge: Gauge<u64>,
    pending_queue_gauge: Gauge<u64>,

    causal_events: Counter<u64>,
    error_components: BoundedLabel,
}

/// Public alias preserving the crate-wide `OtelObserver` type name.
pub type OtelObserver = OtlpObserver;

impl OtlpObserver {
    /// Initialize OTLP HTTP/protobuf trace and metric exporters targeting `otlp_endpoint`.
    pub fn new(otlp_endpoint: Option<&str>, service_id: Option<&str>) -> Result<Self, String> {
        let target_url = otlp_endpoint.unwrap_or(DEFAULT_OTLP_HTTP_URL);
        let svc_name = service_id.unwrap_or(DEFAULT_SERVICE_ID);

        let trace_handle = init_otlp_tracer(target_url, svc_name)?;
        global::set_tracer_provider(trace_handle.clone());

        let meter_handle = init_otlp_meter(target_url, svc_name)?;
        global::set_meter_provider(meter_handle.clone());

        let prx_meter = global::meter(DEFAULT_SERVICE_ID);

        let instance = Self {
            trace_handle,
            meter_handle,
            starts_counter: register_u64_counter(&prx_meter, "prx.agent.starts", "Count of started agent sessions"),
            turn_elapsed_hist: register_seconds_hist(
                &prx_meter,
                "prx.agent.duration",
                "Elapsed seconds per agent turn",
            ),
            provider_calls: register_u64_counter(&prx_meter, "prx.llm.calls", "Count of LLM provider calls"),
            provider_elapsed_hist: register_seconds_hist(
                &prx_meter,
                "prx.llm.duration",
                "Elapsed seconds per LLM provider call",
            ),
            tool_invocations: register_u64_counter(&prx_meter, "prx.tool.calls", "Count of tool invocations"),
            batch_counter: register_u64_counter(&prx_meter, "prx.tool.batches", "Count of read-only tool batches"),
            tool_elapsed_hist: register_seconds_hist(&prx_meter, "prx.tool.duration", "Elapsed seconds per tool call"),
            channel_traffic: register_u64_counter(
                &prx_meter,
                "prx.channel.messages",
                "Count of inbound and outbound channel messages",
            ),
            tick_counter: register_u64_counter(&prx_meter, "prx.heartbeat.ticks", "Count of runtime heartbeat ticks"),
            subsystem_errors: register_u64_counter(&prx_meter, "prx.errors", "Count of operational errors"),
            latency_hist: register_seconds_hist(&prx_meter, "prx.request.latency", "Observed request latency"),
            token_counter: register_u64_counter(&prx_meter, "prx.tokens.used", "Monotonic count of consumed tokens"),
            live_sessions_gauge: prx_meter
                .u64_gauge("prx.sessions.active")
                .with_description("Active concurrent sessions")
                .build(),
            pending_queue_gauge: prx_meter
                .u64_gauge("prx.queue.depth")
                .with_description("Inbound message queue depth")
                .build(),
            causal_events: register_u64_counter(
                &prx_meter,
                "prx.causal.events",
                "Decision-plane events by kind, backend, and error class",
            ),
            error_components: BoundedLabel::new(COMPONENT_LABEL_CAP),
        };
        Ok(instance)
    }

    pub(super) fn scrubbed_error_attrs(&self, component: &str, raw_msg: &str) -> (Vec<KeyValue>, String) {
        let scrubbed = crate::security::redaction::redact_secrets(raw_msg);
        let bounded_comp = self.error_components.label(component).to_owned();
        let kvs = vec![
            KeyValue::new("component", bounded_comp),
            KeyValue::new("error.message", scrubbed.clone()),
        ];
        (kvs, scrubbed)
    }

    fn observe_llm_response(&self, raw_prov: &str, raw_mdl: &str, elapsed: Duration, ok: bool) {
        let elapsed_s = elapsed.as_secs_f64();
        let prov = provider_label(raw_prov);
        let mdl = model_label(raw_mdl).into_owned();
        let metric_kvs = [
            KeyValue::new("provider", prov.clone()),
            KeyValue::new("model", mdl.clone()),
            KeyValue::new("success", if ok { "true" } else { "false" }),
        ];
        self.provider_calls.add(1, &metric_kvs);
        self.provider_elapsed_hist.record(elapsed_s, &metric_kvs);

        let st = if ok { Status::Ok } else { Status::error("") };
        emit_internal_span(
            "llm.call",
            Some(span_origin_time(elapsed)),
            vec![
                KeyValue::new("provider", prov),
                KeyValue::new("model", mdl),
                KeyValue::new("success", ok),
                KeyValue::new("duration_s", elapsed_s),
            ],
            Some(st),
        );
    }

    fn observe_turn_end(
        &self,
        raw_prov: &str,
        raw_mdl: &str,
        elapsed: Duration,
        opt_toks: Option<u64>,
        opt_usd: Option<f64>,
    ) {
        let elapsed_s = elapsed.as_secs_f64();
        let prov = provider_label(raw_prov);
        let mdl = model_label(raw_mdl).into_owned();

        let mut span_kvs = vec![
            KeyValue::new("provider", prov.clone()),
            KeyValue::new("model", mdl.clone()),
            KeyValue::new("duration_s", elapsed_s),
        ];
        if let Some(toks) = opt_toks {
            span_kvs.push(KeyValue::new("tokens_used", i64::try_from(toks).unwrap_or(i64::MAX)));
        }
        if let Some(usd) = opt_usd {
            span_kvs.push(KeyValue::new("cost_usd", usd));
        }
        emit_internal_span("agent.invocation", Some(span_origin_time(elapsed)), span_kvs, None);

        self.turn_elapsed_hist.record(
            elapsed_s,
            &[KeyValue::new("provider", prov), KeyValue::new("model", mdl)],
        );
    }

    fn observe_tool_call(&self, raw_tool: &str, elapsed: Duration, ok: bool) {
        let elapsed_s = elapsed.as_secs_f64();
        let bounded_tool = tool_label(raw_tool).to_owned();
        let st = if ok { Status::Ok } else { Status::error("") };
        emit_internal_span(
            "tool.call",
            Some(span_origin_time(elapsed)),
            vec![
                KeyValue::new("tool.name", bounded_tool.clone()),
                KeyValue::new("tool.success", ok),
                KeyValue::new("duration_s", elapsed_s),
            ],
            Some(st),
        );

        let call_kvs = [
            KeyValue::new("tool", bounded_tool.clone()),
            KeyValue::new("success", if ok { "true" } else { "false" }),
        ];
        self.tool_invocations.add(1, &call_kvs);
        self.tool_elapsed_hist
            .record(elapsed_s, &[KeyValue::new("tool", bounded_tool)]);
    }
}

/// Bounded metric attributes for causal decision events (never high-cardinality lineage).
fn causal_metric_attributes(causal: &crate::observability::causal_event::CausalEvent) -> [KeyValue; 3] {
    let attrs = &causal.fields;
    let backend_tag = attrs
        .backend
        .map_or("none", crate::config::schema::decision_engine::BackendKind::as_str);
    [
        KeyValue::new("kind", causal.kind.as_str()),
        KeyValue::new("backend", backend_tag),
        KeyValue::new("class", attrs.error_class.unwrap_or("none")),
    ]
}

/// Trace span attributes for causal events, carrying lineage IDs and allowlisted model labels.
fn causal_span_attributes(causal: &crate::observability::causal_event::CausalEvent) -> Vec<KeyValue> {
    let attrs = &causal.fields;
    let trace_ctx = &causal.lineage;
    let backend_tag = attrs
        .backend
        .map_or("none", crate::config::schema::decision_engine::BackendKind::as_str);

    let mut kvs = vec![
        KeyValue::new("causal.kind", causal.kind.as_str()),
        KeyValue::new("causal.workspace", trace_ctx.workspace_id.to_string()),
        KeyValue::new("causal.backend", backend_tag),
        KeyValue::new("causal.class", attrs.error_class.unwrap_or("none")),
    ];

    for (attr_key, opt_val) in [
        ("causal.owner", &trace_ctx.owner_id),
        ("causal.session", &trace_ctx.session_key),
        ("causal.run", &trace_ctx.run_id),
        ("causal.task", &trace_ctx.task_id),
        ("causal.source_event", &trace_ctx.source_event_id),
        ("causal.causation_event", &trace_ctx.causation_event_id),
        ("causal.decision", &trace_ctx.decision_id),
    ] {
        if let Some(present) = opt_val {
            kvs.push(KeyValue::new(attr_key, present.to_string()));
        }
    }

    if let Some(raw_model) = &attrs.configured_model {
        kvs.push(KeyValue::new("causal.model", model_label(raw_model).into_owned()));
    }
    if let Some(elapsed_ms) = attrs.latency_ms {
        kvs.push(KeyValue::new(
            "causal.latency_ms",
            i64::try_from(elapsed_ms).unwrap_or(i64::MAX),
        ));
    }
    kvs
}

impl Observer for OtlpObserver {
    fn record_event(&self, signal: &ObserverEvent) {
        match signal {
            Ev::AgentStart {
                provider: raw_prov,
                model: raw_mdl,
            } => {
                let kvs = [
                    KeyValue::new("provider", provider_label(raw_prov)),
                    KeyValue::new("model", model_label(raw_mdl).into_owned()),
                ];
                self.starts_counter.add(1, &kvs);
            }
            Ev::LlmResponse {
                provider: prov,
                model: mdl,
                duration: dur,
                success: ok,
                ..
            } => self.observe_llm_response(prov, mdl, *dur, *ok),
            Ev::AgentEnd {
                provider: prov,
                model: mdl,
                duration: dur,
                tokens_used: toks,
                cost_usd: usd,
            } => self.observe_turn_end(prov, mdl, *dur, *toks, *usd),
            Ev::ToolCall {
                tool: tool_id,
                duration: dur,
                success: ok,
            } => self.observe_tool_call(tool_id, *dur, *ok),
            Ev::ToolBatch {
                batch_size,
                concurrency_window,
            } => {
                let batch_kvs = [
                    KeyValue::new("batch_size", i64::try_from(*batch_size).unwrap_or(i64::MAX)),
                    KeyValue::new(
                        "concurrency_window",
                        i64::try_from(*concurrency_window).unwrap_or(i64::MAX),
                    ),
                ];
                self.batch_counter.add(1, &batch_kvs);
            }
            Ev::ChannelMessage {
                channel: raw_ch,
                direction: raw_dir,
            } => {
                let chan_kvs = [
                    KeyValue::new("channel", channel_label(raw_ch).to_owned()),
                    KeyValue::new("direction", direction_label(raw_dir).to_owned()),
                ];
                self.channel_traffic.add(1, &chan_kvs);
            }
            Ev::HeartbeatTick => self.tick_counter.add(1, &[]),
            Ev::Error {
                component: raw_comp,
                message: raw_msg,
            } => {
                let (span_kvs, scrubbed_text) = self.scrubbed_error_attrs(raw_comp, raw_msg);
                emit_internal_span("error", None, span_kvs, Some(Status::error(scrubbed_text)));
                let err_kvs = [KeyValue::new(
                    "component",
                    self.error_components.label(raw_comp).to_owned(),
                )];
                self.subsystem_errors.add(1, &err_kvs);
            }
            Ev::Causal(causal) => {
                self.causal_events.add(1, &causal_metric_attributes(causal));
                emit_internal_span(causal.kind.as_str(), None, causal_span_attributes(causal), None);
            }
            Ev::LlmRequest { .. } | Ev::ToolCallStart { .. } | Ev::TurnComplete => {}
        }
    }

    fn record_metric(&self, sample: &ObserverMetric) {
        match sample {
            ObserverMetric::RequestLatency(elapsed) => {
                self.latency_hist.record(elapsed.as_secs_f64(), &[]);
            }
            ObserverMetric::TokensUsed(count) => {
                self.token_counter.add(*count, &[]);
            }
            ObserverMetric::ActiveSessions(count) => {
                self.live_sessions_gauge.record(*count, &[]);
            }
            ObserverMetric::QueueDepth(depth) => {
                self.pending_queue_gauge.record(*depth, &[]);
            }
        }
    }

    fn flush(&'_ self) {
        if let Err(err) = self.trace_handle.force_flush() {
            tracing::warn!("OpenTelemetry trace provider flush reported error: {err}");
        }
        if let Err(err) = self.meter_handle.force_flush() {
            tracing::warn!("OpenTelemetry meter provider flush reported error: {err}");
        }
    }

    fn name(&'_ self) -> &'_ str {
        OTEL_BACKEND_ID
    }

    fn as_any(&'_ self) -> &(dyn Any + 'static) {
        let erased: &dyn Any = self;
        erased
    }
}

#[cfg(all(test, not(doctest)))]
#[path = "otel_tests.rs"]
mod otel_tests;
