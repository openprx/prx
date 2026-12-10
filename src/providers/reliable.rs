//! Multi-provider failover chain with exponential retry, key rotation, rate-limit cool-down, and circuit breaking.

use super::Provider;
use super::circuit_breaker::{self, AttemptPermit, BreakerOutcome, BreakerParams, ChainLease, CircuitBreakerRegistry};
use super::liveness::{buffered_cut_applies, watch_buffered};
use super::rate_limit::{self, RateLimitGate};
use super::retry_notice::candidate_label;
use super::traits::{
    ChatMessage, ChatRequest, ChatResponse, ChatTrace, ProviderCapabilities, ProviderRequestMode, StreamChunk,
    StreamError, StreamOptions, StreamResult,
};
use crate::llm::route_decision::{AttemptStatus, ProviderAttempt, ProviderExecutionOutcome, RouteDecision};
use crate::security::redaction::redact_provider_text;
use async_trait::async_trait as prx_async_trait;
#[cfg(test)]
use async_trait::async_trait;
#[cfg(test)]
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

mod retry_policy;
use retry_policy::{
    ChainPasses, FailureLog, RetryCounts, RetrySettings, UNBOUNDED_ATTEMPTS, log_candidate_left, push_failed_attempt,
    push_failure, push_unavailable,
};

mod classify;
#[cfg(test)]
use classify::has_non_retryable_business_code;
use classify::{
    CONTENT_FILTER_STOP_PREFIX, TOOL_CALL_INDEX_LIMIT_PREFIX, is_non_retryable, is_non_retryable_rate_limit,
    is_rate_limited, is_tool_schema_refusal, retry_kind,
};
#[cfg(test)]
use classify::{StreamFailureClass, classify_stream_error, skips_in_place_retry, stream_error_is_tool_schema_refusal};

mod wait;
use wait::parse_retry_after_ms;
#[cfg(test)]
use wait::plan_retry_wait;

mod retry_wait;
use retry_wait::{RetryContext, WaitTarget, notice_fallback};

mod stream_driver;
use stream_driver::{StreamAttempt, drive_streaming_fallback};

const MIN_BACKOFF_FLOOR_MS: u64 = 50;
const MAX_BACKOFF_CEILING_MS: u64 = 10_000;

const fn classify_failure_tag(throttled: bool, terminal: bool) -> &'static str {
    match (throttled, terminal) {
        (true, true) => "rate_limited_non_retryable",
        (true, false) => "rate_limited",
        (false, true) => "non_retryable",
        (false, false) => "retryable",
    }
}

fn summarize_attempt_failure(failure: &anyhow::Error) -> String {
    let scrubbed = if is_tool_schema_refusal(failure) {
        crate::security::redaction::redact_secrets(&failure.to_string())
    } else if let Some(combinator_err) = failure
        .chain()
        .find_map(|cause| cause.downcast_ref::<super::compatible::RootCombinatorRejection>())
    {
        let upstream_part = super::sanitize_api_error(&combinator_err.upstream);
        let hint_part = crate::security::redaction::redact_secrets(&combinator_err.hint);
        format!("{upstream_part}{hint_part}")
    } else {
        let raw_text = failure.to_string();
        super::sanitize_api_error(&raw_text)
    };
    scrubbed.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Terminal error returned when a failover chain exhausts every eligible candidate.
#[derive(Debug, thiserror::Error)]
#[error("{summary}")]
pub struct ProviderChainFailure {
    summary: String,
    tool_schema_refusal: Option<super::ToolSchemaRefusalError>,
}

impl ProviderChainFailure {
    /// Returns the typed tool-schema refusal when every attempted candidate was refused on schema grounds.
    #[must_use]
    pub const fn tool_schema_refusal(&self) -> Option<&super::ToolSchemaRefusalError> {
        self.tool_schema_refusal.as_ref()
    }
}

/// Paired identity, redaction-safe display label, and adapter handle for one chain slot.
pub(in crate::providers::reliable) struct ChainMember {
    pub(in crate::providers::reliable) name: Arc<str>,
    pub(in crate::providers::reliable) key: Arc<str>,
    pub(in crate::providers::reliable) id: super::ProviderId,
    pub(in crate::providers::reliable) provider: Arc<dyn Provider>,
}

/// Pre-verified cost and native-tool admission flags for a fallback `(provider, model)` pair.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FallbackEligibility {
    pub(crate) cost_admitted: bool,
    pub(crate) native_tools: bool,
}

/// Resolver-pinned admission table checked before dispatching to any non-primary candidate.
#[derive(Debug, Clone)]
pub(crate) struct FallbackAdmission {
    primary_provider: super::ProviderId,
    primary_model: String,
    candidates: HashMap<(super::ProviderId, String), FallbackEligibility>,
}

impl FallbackAdmission {
    pub(crate) fn new(primary_provider: super::ProviderId, primary_model: impl Into<String>) -> Self {
        Self {
            primary_provider,
            primary_model: primary_model.into(),
            candidates: HashMap::new(),
        }
    }

    pub(crate) fn insert(
        &mut self,
        provider: super::ProviderId,
        model: impl Into<String>,
        eligibility: FallbackEligibility,
    ) {
        self.candidates.insert((provider, model.into()), eligibility);
    }

    pub(super) fn eligibility(&self, provider: &super::ProviderId, model: &str) -> Option<FallbackEligibility> {
        if provider == &self.primary_provider && model == self.primary_model {
            return Some(FallbackEligibility {
                cost_admitted: true,
                native_tools: true,
            });
        }
        self.candidates.get(&(provider.clone(), model.to_string())).copied()
    }

    fn refusal(
        &self,
        provider: &super::ProviderId,
        display_provider: &str,
        model: &str,
        requires_native_tools: bool,
    ) -> Option<FallbackAdmissionError> {
        let Some(eligibility) = self.eligibility(provider, model) else {
            return Some(FallbackAdmissionError::new(
                display_provider,
                model,
                "pair was not admitted with the resolved chain",
            ));
        };
        if !eligibility.cost_admitted {
            return Some(FallbackAdmissionError::new(
                display_provider,
                model,
                "no valid price is configured",
            ));
        }
        if requires_native_tools && !eligibility.native_tools {
            return Some(FallbackAdmissionError::new(
                display_provider,
                model,
                "NativeTools is not verified",
            ));
        }
        None
    }
}

/// Local pre-transport refusal for an unadmitted fallback candidate.
#[derive(Debug, Clone, thiserror::Error)]
#[error("fallback provider '{provider}' model '{model}' refused before transport: {reason}")]
pub(crate) struct FallbackAdmissionError {
    provider: String,
    model: String,
    reason: &'static str,
}

impl FallbackAdmissionError {
    fn new(provider: &str, model: &str, reason: &'static str) -> Self {
        Self {
            provider: provider.to_string(),
            model: model.to_string(),
            reason,
        }
    }
}

/// Process-salted in-memory key distinguishing chain members whose redacted display labels collide.
fn member_key(label: &str, display: &Arc<str>) -> Arc<str> {
    use std::hash::BuildHasher as _;
    static SALT: std::sync::LazyLock<std::collections::hash_map::RandomState> =
        std::sync::LazyLock::new(std::collections::hash_map::RandomState::new);
    if label == display.as_ref() {
        return Arc::clone(display);
    }
    Arc::from(format!("{display}#{:016x}", SALT.hash_one(label)))
}

/// Per-request set of `(member_key, model)` pairs already ruled out by a local tool-schema refusal.
#[derive(Debug, Default)]
struct RefusedCandidates(Vec<(Arc<str>, String)>);

impl RefusedCandidates {
    fn contains(&self, member_key: &str, model: &str) -> bool {
        self.0
            .iter()
            .any(|(refused, refused_model)| refused.as_ref() == member_key && refused_model == model)
    }

    fn insert(&mut self, member_key: &Arc<str>, model: &str) {
        if !self.contains(member_key, model) {
            self.0.push((Arc::clone(member_key), model.to_string()));
        }
    }
}

fn build_attempt(
    seq: u32,
    member_label: &str,
    served_model: &str,
    started_at: chrono::DateTime<chrono::Utc>,
    finished_at: chrono::DateTime<chrono::Utc>,
    error: Option<&anyhow::Error>,
) -> ProviderAttempt {
    let (status, error_class, error_message) = error.map_or((AttemptStatus::Success, None, None), |err| {
        (
            AttemptStatus::Failed,
            Some(crate::llm::route_decision::classify_provider_error(err)),
            Some(super::sanitize_api_error(&err.to_string()).chars().take(500).collect()),
        )
    });
    ProviderAttempt {
        seq,
        provider: member_label.to_owned(),
        model: served_model.to_owned(),
        started_at,
        finished_at,
        status,
        error_class,
        error_message,
        provider_response_id: None,
    }
}

mod chain_holder {
    use super::{
        Arc, BreakerParams, ChainLease, ChainMember, CircuitBreakerRegistry, Duration, FallbackAdmission, HashMap,
        RateLimitGate,
    };

    /// Resilient multi-provider wrapper orchestrating model fallbacks, provider priority, and backoff retries.
    pub struct FailoverChain {
        pub(in crate::providers::reliable) providers: Vec<ChainMember>,
        pub(in crate::providers::reliable) max_retries: u32,
        pub(in crate::providers::reliable) base_backoff_ms: u64,
        pub(in crate::providers::reliable) model_fallbacks: HashMap<String, Vec<String>>,
        pub(in crate::providers::reliable) fallback_admission: Option<FallbackAdmission>,
        pub(in crate::providers::reliable) unavailable_providers: Vec<(String, String)>,
        pub(in crate::providers::reliable) rate_limit_gate: Arc<RateLimitGate>,
        pub(in crate::providers::reliable) circuit_breaker: Option<(Arc<CircuitBreakerRegistry>, BreakerParams)>,
        pub(in crate::providers::reliable) circuit_lease: Option<Arc<ChainLease>>,
        pub(in crate::providers::reliable) wait_limit: Option<Duration>,
    }
}

pub use self::chain_holder::FailoverChain as ReliableProvider;

type TurnSlice<'a> = &'a [ChatMessage];
type JsonSlice<'a> = &'a [JsonValue];
type ReplyOut = anyhow::Result<ChatResponse>;
type ChunkStream = BoxStream<'static, StreamResult<StreamChunk>>;

impl chain_holder::FailoverChain {
    /// Build a failover chain over `providers` in priority order, redacting URL userinfo from stored labels.
    pub fn new(providers: Vec<(String, Box<dyn Provider>)>, max_retries: u32, base_backoff_ms: u64) -> Self {
        let members = providers
            .into_iter()
            .map(|(label, adapter)| {
                let name: Arc<str> = Arc::from(super::redact_endpoint_userinfo(&label));
                let key = member_key(&label, &name);
                ChainMember {
                    name,
                    key,
                    id: super::ProviderId::of(&label),
                    provider: Arc::from(adapter),
                }
            })
            .collect();
        let retry_budget = max_retries;
        let clamped_backoff = base_backoff_ms.max(MIN_BACKOFF_FLOOR_MS);
        assemble_failover_chain(members, retry_budget, clamped_backoff)
    }

    /// Cap total request time spent waiting across rate limits, cool-downs, and open circuits.
    #[must_use]
    pub fn with_wait_limit(mut self, max_secs: Option<u64>) -> Self {
        self.wait_limit = max_secs.map(Duration::from_secs);
        self
    }

    const fn retry_settings(&self) -> RetrySettings {
        RetrySettings {
            max_retries: self.max_retries,
            base_backoff_ms: self.base_backoff_ms,
            wait_limit: self.wait_limit,
        }
    }

    /// Share a process-wide rate-limit cool-down gate across provider chains.
    #[must_use]
    pub fn with_rate_limit_gate(mut self, gate: Arc<RateLimitGate>) -> Self {
        self.rate_limit_gate = gate;
        self
    }

    /// Enable process-local circuit breaking and register leases for every chain member key.
    #[must_use]
    pub fn with_circuit_breaker(mut self, registry: Arc<CircuitBreakerRegistry>, params: BreakerParams) -> Self {
        self.circuit_lease = Some(Arc::new(
            registry.register(
                self.providers
                    .iter()
                    .map(|member| (Arc::clone(&member.key), Arc::clone(&member.name))),
            ),
        ));
        self.circuit_breaker = Some((registry, params));
        self
    }

    fn admit_circuit(&self, key: &Arc<str>) -> Result<Option<AttemptPermit>, u64> {
        match &self.circuit_breaker {
            Some((registry, params)) => registry.admit(key, *params),
            None => Ok(None),
        }
    }

    /// Configure ordered fallback model chains keyed by primary model identifier.
    #[must_use]
    pub fn with_model_fallbacks(self, mapping: HashMap<String, Vec<String>>) -> Self {
        Self {
            model_fallbacks: mapping,
            ..self
        }
    }

    /// Attach resolver-verified G6/G7 admission facts for fallback candidates.
    #[must_use]
    pub(crate) fn with_fallback_admission(mut self, admission: FallbackAdmission) -> Self {
        self.fallback_admission = Some(admission);
        self
    }

    /// Record providers skipped during chain construction, redacting URL userinfo from both names and reasons.
    pub fn with_unavailable_providers(mut self, unavailable: Vec<(String, String)>) -> Self {
        self.unavailable_providers = unavailable
            .into_iter()
            .map(|(name, reason)| {
                (
                    super::redact_endpoint_userinfo(&name).into_owned(),
                    super::redact_endpoint_userinfo(&reason).into_owned(),
                )
            })
            .collect();
        self
    }

    fn provider_model_compatible(&self, provider_name: &str, model: &str, requested: &str) -> bool {
        let primary = self
            .providers
            .first()
            .is_some_and(|member| member.name.as_ref() == provider_name);
        if super::is_self_hosted_model_server(provider_name) {
            return if primary {
                super::provider_serves_configured_model(provider_name, model)
            } else {
                model != requested && super::names_model_repository(model)
            };
        }
        if primary && model == requested {
            super::provider_serves_configured_model(provider_name, model)
        } else {
            super::provider_matches_model_prefix(provider_name, model)
        }
    }

    fn all_failed_message(&self, failures: &FailureLog, runtime_unavailable: &[(String, String)]) -> String {
        let display = |text: &str| {
            if self.circuit_breaker.is_some() {
                crate::security::redaction::redact_provider_text(text)
            } else {
                text.to_owned()
            }
        };
        let available = self
            .providers
            .iter()
            .map(|member| display(&member.name))
            .collect::<Vec<_>>()
            .join(", ");

        let mut unavailable = self.unavailable_providers.clone();
        unavailable.extend(runtime_unavailable.iter().cloned());
        let unavailable_text = if unavailable.is_empty() {
            "none".to_string()
        } else {
            unavailable
                .into_iter()
                .map(|(name, reason)| format!("{}: {}", display(&name), display(&reason)))
                .collect::<Vec<_>>()
                .join("; ")
        };

        let message = format!(
            "All providers/models failed for this model request (earlier requests in the same turn are unaffected). Available providers: [{available}]. Unavailable providers: {unavailable_text}. Attempts:\n{}",
            failures.render()
        );
        if self.circuit_breaker.is_some() {
            crate::security::redaction::redact_provider_text(&message)
        } else {
            message
        }
    }

    /// Assemble the ordered model sequence `[primary, configured_fallbacks...]`.
    fn candidate_models<'a>(&'a self, primary: &'a str) -> Vec<&'a str> {
        let Some(extras) = self.model_fallbacks.get(primary) else {
            return vec![primary];
        };
        let mut ordered = Vec::with_capacity(1 + extras.len());
        ordered.push(primary);
        for alt in extras {
            ordered.push(alt.as_str());
        }
        ordered
    }

    fn fallback_refusal(
        &self,
        provider: &super::ProviderId,
        display_provider: &str,
        model: &str,
        requires_native_tools: bool,
    ) -> Option<FallbackAdmissionError> {
        self.fallback_admission
            .as_ref()
            .and_then(|admission| admission.refusal(provider, display_provider, model, requires_native_tools))
    }

    /// Shared three-tier buffered failover driver (`candidate_models × members × retries`)
    /// used by non-traced synchronous trait entrypoints.
    async fn run_untraced_failover<Out, Call, Fut>(
        &self,
        requested_model: &str,
        requires_native_tools: bool,
        mut call_member: Call,
    ) -> anyhow::Result<Out>
    where
        Out: Send,
        Call: FnMut(Arc<dyn Provider>, String) -> Fut,
        Fut: Future<Output = anyhow::Result<Out>> + Send,
    {
        let model_sequence = self.candidate_models(requested_model);
        let mut failures = FailureLog::default();
        let mut skipped_members = Vec::new();
        let mut passes = ChainPasses::new(self.wait_limit);

        loop {
            for (model_idx, candidate_model) in model_sequence.iter().copied().enumerate() {
                for (member_idx, member) in self.providers.iter().enumerate() {
                    let member_label = member.name.as_ref();
                    if !passes.includes((model_idx, member_idx)) {
                        continue;
                    }
                    if !self.provider_model_compatible(member_label, candidate_model, requested_model) {
                        push_unavailable(
                            &mut skipped_members,
                            (
                                member_label.to_owned(),
                                format!("model '{candidate_model}' not compatible with provider"),
                            ),
                        );
                        continue;
                    }
                    if let Some(refusal) =
                        self.fallback_refusal(&member.id, member_label, candidate_model, requires_native_tools)
                    {
                        push_unavailable(&mut skipped_members, (member_label.to_owned(), refusal.to_string()));
                        continue;
                    }

                    if !failures.is_empty() {
                        notice_fallback(member_label, candidate_model);
                    }
                    let mut step_backoff_ms = self.base_backoff_ms;
                    let mut saw_throttle = false;

                    let wait_target = WaitTarget {
                        provider_name: member_label,
                        gate_key: &member.key,
                        model: candidate_model,
                        candidate: (model_idx, member_idx),
                    };
                    let is_last_slot = model_idx + 1 == model_sequence.len() && member_idx + 1 == self.providers.len();
                    let standing = passes.standing(wait_target.candidate, is_last_slot);
                    let mut retry_ledger = RetryCounts::default();
                    let mut terminal_give_up = None;

                    for try_idx in 0..UNBOUNDED_ATTEMPTS {
                        self.await_rate_limit_gate(&mut passes, member_label, &member.key, candidate_model)
                            .await
                            .map_err(|limit| self.wait_limit_failure(limit, &failures))?;

                        let breaker_permit = match self.admit_circuit(&member.key) {
                            Ok(permit) => permit,
                            Err(remaining_ms) => {
                                if self
                                    .wait_out_circuit(
                                        &mut passes,
                                        &wait_target,
                                        standing,
                                        &mut retry_ledger,
                                        remaining_ms,
                                    )
                                    .await
                                    .map_err(|limit| self.wait_limit_failure(limit, &failures))?
                                {
                                    continue;
                                }
                                push_unavailable(
                                    &mut skipped_members,
                                    (member_label.to_owned(), circuit_reason(remaining_ms)),
                                );
                                break;
                            }
                        };

                        let fut = call_member(Arc::clone(&member.provider), candidate_model.to_owned());
                        let call_outcome = watch_buffered(
                            candidate_label(member_label, candidate_model),
                            buffered_cut_applies(&member.id),
                            fut,
                        )
                        .await;

                        match call_outcome {
                            Ok(output) => {
                                complete_circuit(breaker_permit, BreakerOutcome::Answered);
                                if try_idx > 0 || candidate_model != requested_model {
                                    tracing::info!(
                                        provider = %redact_provider_text(member_label),
                                        active_model = candidate_model,
                                        retry_index = try_idx,
                                        requested = requested_model,
                                        "failover candidate recovered after retry or fallback"
                                    );
                                }
                                if saw_throttle {
                                    rate_limit::record_recovered(member_label);
                                }
                                return Ok(output);
                            }
                            Err(call_err) => {
                                complete_circuit(breaker_permit, buffered_breaker_outcome(&call_err));
                                let hard_rate_limit = is_non_retryable_rate_limit(&call_err);
                                let fatal_for_member = is_non_retryable(&call_err) || hard_rate_limit;
                                let throttled = is_rate_limited(&call_err);
                                let tag = classify_failure_tag(throttled, fatal_for_member);
                                let summary = summarize_attempt_failure(&call_err);
                                saw_throttle = saw_throttle || (throttled && !fatal_for_member);

                                let kind = retry_kind(&call_err);
                                push_failure(&mut failures, member_label, candidate_model, try_idx + 1, tag, &summary);

                                if fatal_for_member {
                                    tracing::warn!(
                                        provider = %redact_provider_text(member_label),
                                        active_model = candidate_model,
                                        detail = %summary,
                                        "non-retryable provider failure; advancing failover chain"
                                    );
                                    if crate::recovery::overflow::is_context_overflow_error(&call_err) {
                                        let rendered = failures.render();
                                        return Err(anyhow::anyhow!(
                                            "Request exceeds model context window; retries and fallbacks were skipped. Attempts:\n{rendered}"
                                        ));
                                    }
                                    break;
                                }

                                let retry_ctx = RetryContext {
                                    target: &wait_target,
                                    attempt: retry_ledger.taken(kind).saturating_add(1),
                                    failure_reason: tag,
                                    error_detail: &summary,
                                    rate_limited: throttled,
                                    kind,
                                    hint_ms: parse_retry_after_ms(&call_err),
                                };
                                if retry_ledger.may_retry(kind, self.max_retries, standing, retry_ctx.hint_ms) {
                                    retry_ledger.record(kind);
                                    self.wait_before_retry(&mut passes, &retry_ctx, step_backoff_ms, &call_err)
                                        .await
                                        .map_err(|limit| self.wait_limit_failure(limit, &failures))?;
                                    step_backoff_ms = step_backoff_ms.saturating_mul(2).min(MAX_BACKOFF_CEILING_MS);
                                } else {
                                    terminal_give_up = Some((kind, try_idx + 1));
                                    if kind.is_wait_class() {
                                        self.leave_for_pass(&mut passes, &retry_ctx, step_backoff_ms);
                                    }
                                    break;
                                }
                            }
                        }
                    }

                    log_candidate_left(
                        member_label,
                        candidate_model,
                        terminal_give_up,
                        passes.waits(wait_target.candidate),
                    );
                    tracing::warn!(
                        provider = %redact_provider_text(member_label),
                        active_model = candidate_model,
                        "Exhausted retries; advancing to next provider or model"
                    );
                }

                if candidate_model != requested_model {
                    tracing::warn!(
                        requested = requested_model,
                        exhausted_fallback = candidate_model,
                        "fallback model exhausted across all registered providers"
                    );
                }
            }

            if !self
                .wait_for_next_pass(&mut passes, &model_sequence)
                .await
                .map_err(|limit| self.wait_limit_failure(limit, &failures))?
            {
                break;
            }
        }

        Err(anyhow::anyhow!(self.all_failed_message(&failures, &skipped_members)))
    }
}

#[prx_async_trait]
impl Provider for chain_holder::FailoverChain {
    fn accounting_targets(&self, model: &str) -> Option<super::AccountingTargets> {
        let mut targets = super::AccountingTargets::empty();
        for current_model in self.candidate_models(model) {
            for member in &self.providers {
                if self.provider_model_compatible(&member.name, current_model, model)
                    && self
                        .fallback_refusal(&member.id, &member.name, current_model, false)
                        .is_none()
                    && let Some(descriptor) = member.provider.accounting_targets(current_model)
                {
                    targets.append_member(descriptor, &member.name);
                }
            }
        }
        targets.nonempty()
    }

    fn supports_attempt_accounting(&self) -> bool {
        true
    }

    fn capabilities_for(&self, model: &str, mode: ProviderRequestMode) -> ProviderCapabilities {
        if self.fallback_admission.is_some() {
            let mut viable = Vec::new();
            let mut native_viable = Vec::new();
            for current_model in self.candidate_models(model) {
                for member in &self.providers {
                    if !self.provider_model_compatible(&member.name, current_model, model)
                        || (mode == ProviderRequestMode::Streaming && !member.provider.supports_streaming())
                        || self
                            .fallback_refusal(&member.id, &member.name, current_model, false)
                            .is_some()
                    {
                        continue;
                    }
                    let capabilities = member.provider.capabilities_for(current_model, mode);
                    viable.push(capabilities.clone());
                    if self
                        .fallback_refusal(&member.id, &member.name, current_model, true)
                        .is_none()
                    {
                        native_viable.push(capabilities);
                    }
                }
            }
            let vision = viable
                .first()
                .is_some_and(|first| first.vision && viable.iter().all(|next| next.vision));
            let native_tool_calling = native_viable.first().is_some_and(|first| {
                first.native_tool_calling && native_viable.iter().all(|next| next.native_tool_calling)
            });
            return ProviderCapabilities {
                native_tool_calling,
                vision,
            };
        }
        let mut matched = self
            .providers
            .iter()
            .filter(|member| {
                self.provider_model_compatible(&member.name, model, model)
                    && (mode == ProviderRequestMode::NonStreaming || member.provider.supports_streaming())
            })
            .map(|member| member.provider.capabilities_for(model, mode));
        let Some(first) = matched.next() else {
            return ProviderCapabilities::default();
        };
        matched.fold(first, |current, next| ProviderCapabilities {
            native_tool_calling: current.native_tool_calling && next.native_tool_calling,
            vision: current.vision && next.vision,
        })
    }

    fn tool_schema_dialect(&self) -> crate::tools::ToolSchemaDialect {
        super::traits::unanimous_dialect(
            self.providers
                .iter()
                .map(|member| member.provider.tool_schema_dialect()),
        )
    }

    fn tool_schema_dialect_for(&self, model: &str) -> crate::tools::ToolSchemaDialect {
        let models = self.candidate_models(model);
        if self.fallback_admission.is_some() {
            return super::traits::unanimous_dialect(self.providers.iter().flat_map(|member| {
                models
                    .iter()
                    .filter(move |candidate| {
                        self.fallback_refusal(&member.id, &member.name, candidate, true)
                            .is_none()
                    })
                    .map(move |candidate| member.provider.tool_schema_dialect_for(candidate))
            }));
        }
        super::traits::unanimous_dialect(self.providers.iter().flat_map(|member| {
            models
                .iter()
                .map(move |candidate| member.provider.tool_schema_dialect_for(candidate))
        }))
    }

    fn tool_schema_dialect_of_member(&self, member: &str, model: &str) -> Option<crate::tools::ToolSchemaDialect> {
        self.providers
            .iter()
            .find(|candidate| &*candidate.key == member)
            .or_else(|| self.providers.iter().find(|candidate| &*candidate.name == member))
            .map(|candidate| candidate.provider.tool_schema_dialect_for(model))
    }

    async fn warmup(&'_ self) -> anyhow::Result<()> {
        for member in &self.providers {
            let shown_label = redact_provider_text(&member.name);
            tracing::info!(provider = %shown_label, "Warming up provider connection pool");
            if let Err(_warmup_err) = member.provider.warmup().await {
                tracing::warn!(provider = %shown_label, "Warmup failed (non-fatal)");
            }
        }
        Ok(())
    }

    async fn chat_with_system(&self, sys: Option<&str>, prompt: &str, m: &str, temp: f64) -> anyhow::Result<String> {
        self.run_untraced_failover(m, false, |adapter, active_model| async move {
            adapter.chat_with_system(sys, prompt, &active_model, temp).await
        })
        .await
    }

    async fn chat_with_history(&'_ self, turns: TurnSlice<'_>, m: &str, temp: f64) -> anyhow::Result<String> {
        self.run_untraced_failover(m, false, |adapter, active_model| async move {
            adapter.chat_with_history(turns, &active_model, temp).await
        })
        .await
    }

    async fn chat(&self, request: ChatRequest<'_>, model: &str, temperature: f64) -> anyhow::Result<ChatResponse> {
        Ok(self.chat_traced(request, model, temperature).await?.response)
    }

    async fn chat_traced(&self, request: ChatRequest<'_>, model: &str, temperature: f64) -> anyhow::Result<ChatTrace> {
        let model_sequence = self.candidate_models(model);
        let mut failures = FailureLog::default();
        let mut runtime_unavailable = Vec::new();
        let mut attempts: Vec<ProviderAttempt> = Vec::new();
        let mut seq: u32 = 0;
        let mut refused = RefusedCandidates::default();
        let mut chain_refusal: Option<super::ToolSchemaRefusalError> = None;
        let mut every_failure_refused = true;

        let mut passes = ChainPasses::new(self.wait_limit);
        loop {
            for (model_index, active_model) in model_sequence.iter().copied().enumerate() {
                for (provider_index, member) in self.providers.iter().enumerate() {
                    let member_label = member.name.as_ref();
                    let gate_key = &member.key;
                    let provider_id = &member.id;
                    let adapter = &member.provider;

                    if !passes.includes((model_index, provider_index)) {
                        continue;
                    }
                    if !self.provider_model_compatible(member_label, active_model, model) {
                        push_unavailable(
                            &mut runtime_unavailable,
                            (
                                member_label.to_owned(),
                                format!("model '{active_model}' not compatible with provider"),
                            ),
                        );
                        continue;
                    }
                    if let Some(refusal) = self.fallback_refusal(
                        provider_id,
                        member_label,
                        active_model,
                        request.tools.is_some_and(|tools| !tools.is_empty()),
                    ) {
                        push_unavailable(&mut runtime_unavailable, (member_label.to_owned(), refusal.to_string()));
                        continue;
                    }
                    if refused.contains(gate_key, active_model) {
                        continue;
                    }

                    if !failures.is_empty() {
                        notice_fallback(member_label, active_model);
                    }
                    let mut step_backoff_ms = self.base_backoff_ms;
                    let mut rate_limited_seen = false;

                    let target = WaitTarget {
                        provider_name: member_label,
                        gate_key,
                        model: active_model,
                        candidate: (model_index, provider_index),
                    };
                    let standing = passes.standing(
                        target.candidate,
                        model_index + 1 == model_sequence.len() && provider_index + 1 == self.providers.len(),
                    );
                    let mut retries = RetryCounts::default();
                    let mut exhausted = None;

                    'member_retries: for try_idx in 0..UNBOUNDED_ATTEMPTS {
                        super::attempt_accounting::ensure_supported(adapter.as_ref())?;
                        self.await_rate_limit_gate(&mut passes, member_label, gate_key, active_model)
                            .await
                            .map_err(|limit| self.wait_limit_failure(limit, &failures))?;
                        let permit = match self.admit_circuit(gate_key) {
                            Ok(permit) => permit,
                            Err(ms) => {
                                if self
                                    .wait_out_circuit(&mut passes, &target, standing, &mut retries, ms)
                                    .await
                                    .map_err(|limit| self.wait_limit_failure(limit, &failures))?
                                {
                                    continue;
                                }
                                push_unavailable(
                                    &mut runtime_unavailable,
                                    (member_label.to_owned(), circuit_reason(ms)),
                                );
                                break;
                            }
                        };
                        let attempt_started_at = chrono::Utc::now();
                        let watched = watch_buffered(
                            candidate_label(member_label, active_model),
                            buffered_cut_applies(provider_id),
                            adapter.chat_traced(request, active_model, temperature),
                        )
                        .await;

                        match watched {
                            Ok(trace) => {
                                complete_circuit(permit, BreakerOutcome::Answered);
                                if try_idx > 0 || active_model != model {
                                    tracing::info!(
                                        provider = %redact_provider_text(member_label),
                                        active_model = active_model,
                                        retry_index = try_idx,
                                        requested = model,
                                        "traced failover candidate recovered"
                                    );
                                }
                                if rate_limited_seen {
                                    rate_limit::record_recovered(member_label);
                                }
                                let provider_response_id = trace
                                    .attempts
                                    .iter()
                                    .rev()
                                    .find(|a| a.status == AttemptStatus::Success)
                                    .and_then(|a| a.provider_response_id.clone());
                                seq = seq.saturating_add(1);
                                let mut succeeded = build_attempt(
                                    seq,
                                    member_label,
                                    active_model,
                                    attempt_started_at,
                                    chrono::Utc::now(),
                                    None,
                                );
                                succeeded.provider_response_id = provider_response_id;
                                attempts.push(succeeded);
                                return Ok(ChatTrace {
                                    response: trace.response,
                                    attempts,
                                    final_provider: member_label.to_owned(),
                                    final_model: active_model.to_owned(),
                                    served_member: Some(gate_key.to_string()),
                                    tokens_used: trace.tokens_used,
                                });
                            }
                            Err(call_err) => {
                                complete_circuit(permit, buffered_breaker_outcome(&call_err));
                                if super::attempt_accounting::is_local_refusal(&call_err) {
                                    return Err(call_err);
                                }
                                let hard_rate_limit = is_non_retryable_rate_limit(&call_err);
                                let fatal_for_member = is_non_retryable(&call_err) || hard_rate_limit;
                                let throttled = is_rate_limited(&call_err);
                                let tag = classify_failure_tag(throttled, fatal_for_member);
                                let summary = summarize_attempt_failure(&call_err);
                                rate_limited_seen = rate_limited_seen || (throttled && !fatal_for_member);

                                let failure_refusal = call_err
                                    .chain()
                                    .find_map(|cause| cause.downcast_ref::<super::ToolSchemaRefusalError>());
                                match failure_refusal {
                                    Some(refusal) => {
                                        chain_refusal.get_or_insert_with(|| refusal.clone());
                                    }
                                    None => every_failure_refused = false,
                                }

                                let kind = retry_kind(&call_err);
                                push_failure(&mut failures, member_label, active_model, try_idx + 1, tag, &summary);
                                seq = seq.saturating_add(1);
                                push_failed_attempt(
                                    &mut attempts,
                                    build_attempt(
                                        seq,
                                        member_label,
                                        active_model,
                                        attempt_started_at,
                                        chrono::Utc::now(),
                                        Some(&call_err),
                                    ),
                                );

                                if fatal_for_member {
                                    let shown_label = redact_provider_text(member_label);
                                    tracing::warn!(provider = %shown_label, model = active_model, detail = %summary, "advancing chain");

                                    if crate::recovery::overflow::is_context_overflow_error(&call_err) {
                                        let rendered = failures.render();
                                        return Err(anyhow::anyhow!(
                                            "Request exceeds model context window; retries and fallbacks were skipped. Attempts:\n{rendered}"
                                        ));
                                    }

                                    if failure_refusal.is_some() {
                                        refused.insert(gate_key, active_model);
                                    }
                                    break 'member_retries;
                                }

                                let ctx = RetryContext {
                                    target: &target,
                                    attempt: retries.taken(kind).saturating_add(1),
                                    failure_reason: tag,
                                    error_detail: &summary,
                                    rate_limited: throttled,
                                    kind,
                                    hint_ms: parse_retry_after_ms(&call_err),
                                };
                                if retries.may_retry(kind, self.max_retries, standing, ctx.hint_ms) {
                                    retries.record(kind);
                                    self.wait_before_retry(&mut passes, &ctx, step_backoff_ms, &call_err)
                                        .await
                                        .map_err(|limit| self.wait_limit_failure(limit, &failures))?;
                                    step_backoff_ms = step_backoff_ms.saturating_mul(2).min(MAX_BACKOFF_CEILING_MS);
                                } else {
                                    exhausted = Some((kind, try_idx + 1));
                                    if kind.is_wait_class() {
                                        self.leave_for_pass(&mut passes, &ctx, step_backoff_ms);
                                    }
                                    break;
                                }
                            }
                        }
                    }

                    log_candidate_left(member_label, active_model, exhausted, passes.waits(target.candidate));
                    let shown_label = redact_provider_text(member_label);
                    tracing::warn!(
                        provider = %shown_label,
                        model = active_model,
                        "Exhausted retries; advancing traced chain"
                    );
                }
            }
            if !self
                .wait_for_next_pass(&mut passes, &model_sequence)
                .await
                .map_err(|limit| self.wait_limit_failure(limit, &failures))?
            {
                break;
            }
        }

        Err(ProviderChainFailure {
            summary: self.all_failed_message(&failures, &runtime_unavailable),
            tool_schema_refusal: chain_refusal.filter(|_| every_failure_refused),
        }
        .into())
    }

    async fn chat_with_decision(
        &self,
        decision: &RouteDecision,
        request: ChatRequest<'_>,
        temperature: f64,
    ) -> anyhow::Result<(ChatResponse, ProviderExecutionOutcome)> {
        let started_at = chrono::Utc::now();
        let trace = self
            .chat_traced(request, decision.effective_model(), temperature)
            .await?;
        let finished_at = chrono::Utc::now();
        let outcome = ProviderExecutionOutcome::from_trace_with_usage(
            decision,
            trace.attempts,
            trace.final_provider,
            trace.final_model,
            started_at,
            finished_at,
            false,
            trace.tokens_used,
        );
        Ok((trace.response, outcome))
    }

    fn supports_native_tools(&'_ self) -> core::primitive::bool {
        let members = &self.providers;
        members.iter().any(|entry| entry.provider.supports_native_tools())
    }

    fn supports_vision(&'_ self) -> core::primitive::bool {
        let members = &self.providers;
        members.iter().any(|entry| entry.provider.supports_vision())
    }

    async fn chat_with_tools(&self, h: TurnSlice<'_>, f: JsonSlice<'_>, m: &str, t: f64) -> ReplyOut {
        let has_tools = !f.is_empty();
        self.run_untraced_failover(m, has_tools, |adapter, active_model| async move {
            adapter.chat_with_tools(h, f, &active_model, t).await
        })
        .await
    }

    fn supports_streaming(&'_ self) -> core::primitive::bool {
        let members = &self.providers;
        members.iter().any(|entry| entry.provider.supports_streaming())
    }

    fn stream_chat_with_history(&self, h: TurnSlice<'_>, m: &str, temp: f64, opts: StreamOptions) -> ChunkStream {
        let attempts = self.streaming_attempts(m, &opts);
        if attempts.is_empty() {
            return no_streaming_provider_stream();
        }
        let owned_history: Vec<ChatMessage> = h.to_vec();
        drive_streaming_fallback(
            attempts,
            temp,
            opts,
            self.retry_settings(),
            Arc::clone(&self.rate_limit_gate),
            move |adapter, active_model, call_temp, call_opts| {
                adapter.stream_chat_with_history(&owned_history, active_model, call_temp, call_opts)
            },
        )
    }

    fn stream_chat_with_system(&self, sy: OptStr<'_>, pr: &str, md: &str, tp: f64, op: StreamOptions) -> ChunkStream {
        let attempts = self.streaming_attempts(md, &op);
        if attempts.is_empty() {
            return no_streaming_provider_stream();
        }
        let owned_sys = sy.map(ToOwned::to_owned);
        let owned_prompt = pr.to_owned();
        drive_streaming_fallback(
            attempts,
            tp,
            op,
            self.retry_settings(),
            Arc::clone(&self.rate_limit_gate),
            move |adapter, active_model, call_temp, call_opts| {
                adapter.stream_chat_with_system(owned_sys.as_deref(), &owned_prompt, active_model, call_temp, call_opts)
            },
        )
    }
}

impl chain_holder::FailoverChain {
    fn streaming_attempts(&self, model: &str, options: &StreamOptions) -> Vec<StreamAttempt> {
        if !options.enabled {
            return Vec::new();
        }
        let mut attempts = Vec::new();
        let needs_tools = options.tools.as_ref().is_some_and(|tools| !tools.is_empty());
        for active_model in self.candidate_models(model) {
            for member in &self.providers {
                let can_stream = member.provider.supports_streaming();
                let model_ok = self.provider_model_compatible(&member.name, active_model, model);
                let admitted = self
                    .fallback_refusal(&member.id, &member.name, active_model, needs_tools)
                    .is_none();
                if can_stream && model_ok && admitted {
                    attempts.push(StreamAttempt {
                        provider_name: Arc::clone(&member.name),
                        member_key: Arc::clone(&member.key),
                        provider: Arc::clone(&member.provider),
                        circuit_breaker: self.circuit_breaker.clone(),
                        _lease: self.circuit_lease.clone(),
                        model: active_model.to_owned(),
                    });
                }
            }
        }
        attempts
    }
}

fn circuit_reason(ms: u64) -> String {
    format!("circuit open; next probe in {}s", ms.div_ceil(1000))
}

fn complete_circuit(permit: Option<AttemptPermit>, outcome: BreakerOutcome) {
    if let Some(permit) = permit {
        permit.complete(outcome);
    }
}

fn buffered_breaker_outcome(err: &anyhow::Error) -> BreakerOutcome {
    circuit_breaker::classify(
        is_tool_schema_refusal(err) || super::attempt_accounting::is_local_refusal(err),
        is_rate_limited(err) || is_non_retryable_rate_limit(err) || is_non_retryable(err),
    )
}

/// Build the stream error emitted when an upstream stops due to a content filter.
pub(crate) fn content_filter_stop(provider: &str, detail: &str) -> StreamError {
    StreamError::Provider(format!("{CONTENT_FILTER_STOP_PREFIX} ({provider}): {detail}"))
}

/// Build the stream error emitted when a streamed tool-call slot exceeds `max`.
pub(crate) fn tool_call_index_over_limit(provider: &str, index: usize, max: usize) -> StreamError {
    StreamError::InvalidSse(format!(
        "{TOOL_CALL_INDEX_LIMIT_PREFIX} ({provider}): index {index} exceeds the supported maximum {max}"
    ))
}

/// Convert an in-stream `{"error": {...}}` frame into a sanitized [`StreamError`].
pub(crate) fn in_stream_error_object(
    provider: &str,
    kind: Option<String>,
    code: Option<JsonValue>,
    message: Option<String>,
) -> StreamError {
    let code = code.map(|raw_code| match raw_code {
        JsonValue::String(s) => s,
        other => other.to_string(),
    });
    let is_filter = [kind.as_deref(), code.as_deref()]
        .into_iter()
        .flatten()
        .any(|value| matches!(value, "content_filter" | "content_policy_violation"));
    let label: String = kind
        .or(code)
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        .take(64)
        .collect();
    let label = if label.is_empty() {
        "unknown_error".to_string()
    } else {
        label
    };
    let message: String = message.unwrap_or_default().chars().take(300).collect();
    if is_filter {
        content_filter_stop(provider, &format!("error {label}: {message}"))
    } else {
        StreamError::Provider(format!("{provider} stream error ({label}): {message}"))
    }
}

type OptStr<'a> = Option<&'a str>;

fn assemble_failover_chain(
    members: Vec<ChainMember>,
    retry_budget: u32,
    clamped_backoff: u64,
) -> chain_holder::FailoverChain {
    chain_holder::FailoverChain {
        providers: members,
        max_retries: retry_budget,
        base_backoff_ms: clamped_backoff,
        model_fallbacks: HashMap::default(),
        fallback_admission: None,
        unavailable_providers: Vec::new(),
        rate_limit_gate: Arc::new(RateLimitGate::new()),
        circuit_breaker: None,
        circuit_lease: None,
        wait_limit: None,
    }
}

fn no_streaming_provider_stream() -> ChunkStream {
    let err = StreamError::Provider(String::from("No provider supports streaming"));
    Box::pin(stream::once(async move { Err(err) }))
}

#[cfg(all(test, not(doctest)))]
#[allow(clippy::expect_used, clippy::panic)]
mod tests;

/// Loopback SSE and silent-socket test servers verifying connection release on dropped streams.
#[cfg(all(test, not(doctest)))]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
pub(crate) mod stream_release_probe {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// Serve `first` at `path` as `text/event-stream`, then remain silent until dropped.
    pub(crate) async fn spawn_silent_after_first_record_stub(
        path: &'static str,
        first: &'static str,
    ) -> (String, Arc<AtomicBool>, tokio::task::JoinHandle<()>) {
        use axum::{Router, body::Body, http::header, routing::post};
        use futures_util::StreamExt;

        let released = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&released);
        let app = Router::new().route(
            path,
            post(move || {
                let flag = Arc::clone(&flag);
                async move {
                    let guard = DropFlag(flag);
                    let body = futures_util::stream::once(async move { Ok::<_, std::convert::Infallible>(first) })
                        .chain(futures_util::stream::pending())
                        .map(move |item| {
                            let _keep = &guard;
                            item
                        });
                    ([(header::CONTENT_TYPE, "text/event-stream")], Body::from_stream(body))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test: bind loopback");
        let addr = listener.local_addr().expect("test: loopback addr");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), released, server)
    }

    /// Spawn a TCP listener that reads request bytes without sending HTTP headers.
    pub(crate) async fn spawn_never_answering_server() -> (
        String,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        use std::sync::atomic::AtomicUsize;
        use tokio::io::AsyncReadExt;

        let accepted = Arc::new(AtomicUsize::new(0));
        let closed = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test: bind loopback");
        let addr = listener.local_addr().expect("test: loopback addr");
        let (accepted_in, closed_in) = (Arc::clone(&accepted), Arc::clone(&closed));
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                accepted_in.fetch_add(1, Ordering::SeqCst);
                let closed = Arc::clone(&closed_in);
                tokio::spawn(async move {
                    let mut buf = [0_u8; 4096];
                    loop {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                    }
                    closed.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        (format!("http://{addr}"), accepted, closed, server)
    }

    /// Poll `released` for up to 5 seconds.
    pub(crate) async fn wait_released(released: &AtomicBool) -> bool {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !released.load(Ordering::SeqCst) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        released.load(Ordering::SeqCst)
    }
}
