use super::Provider;
use super::circuit_breaker::{self, AttemptPermit, BreakerOutcome, BreakerParams, ChainLease, CircuitBreakerRegistry};
use super::liveness::notice_while;
use super::rate_limit::{self, RateLimitGate};
use super::retry_notice::candidate_label;
use super::traits::{
    ChatMessage, ChatRequest, ChatResponse, ChatTrace, ProviderCapabilities, ProviderRequestMode, StreamChunk,
    StreamOptions, StreamResult,
};
use crate::llm::route_decision::{AttemptStatus, ProviderAttempt, ProviderExecutionOutcome, RouteDecision};
use crate::security::redaction::redact_provider_text;
use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use std::collections::HashMap;
use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;

mod retry_policy;
use retry_policy::{ChainPasses, RetryCounts, RetrySettings, UNBOUNDED_ATTEMPTS, log_candidate_left};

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

const fn failure_reason(rate_limited: bool, non_retryable: bool) -> &'static str {
    if rate_limited && non_retryable {
        "rate_limited_non_retryable"
    } else if rate_limited {
        "rate_limited"
    } else if non_retryable {
        "non_retryable"
    } else {
        "retryable"
    }
}

fn compact_error_detail(err: &anyhow::Error) -> String {
    // A tool-schema refusal carries no upstream body, only tool names,
    // keywords, the model and the (redacted) provider label, and every part of
    // it is needed to act on it: the 200-character clip used to cut the tool
    // list and always cut the configuration to add. It is scrubbed but not
    // clipped.
    // Likewise the declaration hint on an upstream root-combinator
    // rejection: the upstream body is clipped as usual, the hint is kept.
    let detail = if is_tool_schema_refusal(err) {
        crate::security::redaction::redact_secrets(&err.to_string())
    } else if let Some(rejection) = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<super::compatible::RootCombinatorRejection>())
    {
        format!(
            "{}{}",
            super::sanitize_api_error(&rejection.upstream),
            crate::security::redaction::redact_secrets(&rejection.hint)
        )
    } else {
        super::sanitize_api_error(&err.to_string())
    };
    detail.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A failover chain that ran out of candidates.
///
/// Its rendering is the all-failed summary every caller already printed. It
/// also carries, typed, the tool-schema refusal, when every attempt the chain
/// made was refused: that is a configuration problem an operator has to fix,
/// not a transient failure, and the surfaces above the provider (channels,
/// the gateway) report it differently without matching text. A chain in
/// which any tried candidate failed for another reason (a 503 before or
/// after the refusal) carries no refusal, so that failure is what is
/// reported (SP-INT2 a52, D-069 L-1); the summary still lists every attempt.
#[derive(Debug, thiserror::Error)]
#[error("{summary}")]
pub struct ProviderChainFailure {
    summary: String,
    tool_schema_refusal: Option<super::ToolSchemaRefusalError>,
}

impl ProviderChainFailure {
    /// The tool-schema refusal that ended this chain: every attempt it made
    /// was refused.
    #[must_use]
    pub const fn tool_schema_refusal(&self) -> Option<&super::ToolSchemaRefusalError> {
        self.tool_schema_refusal.as_ref()
    }
}

/// One member of a failover chain: its display name, its unique key and its
/// provider, kept together so they can never fall out of step.
struct ChainMember {
    /// The label as it may be printed: URL userinfo redacted. Every log line,
    /// record, summary and telemetry entry names the member by this.
    name: Arc<str>,
    /// The key its refusals and rate-limit cool-down are kept under
    /// ([`member_key`]). The display name is not enough: two labels that
    /// differ only in URL userinfo print the same, but are two providers.
    /// In-process only: never printed, recorded or persisted.
    key: Arc<str>,
    /// Canonical provider identity used only for admission comparisons. Its
    /// raw form may contain URL userinfo, so it is never printed.
    id: super::ProviderId,
    provider: Arc<dyn Provider>,
}

/// The gate facts for one fallback provider/model pair.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FallbackEligibility {
    pub(crate) cost_admitted: bool,
    pub(crate) native_tools: bool,
}

/// Admission facts pinned when a resolver-built provider chain is created.
///
/// The primary pair already passed G6/G7. Every other pair must be present in
/// this map before the reliability loop may send it a request.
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

/// A fallback rejected locally before any transport starts.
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

/// The key a chain member's refusals and rate-limit cool-down are kept under.
///
/// A label without URL userinfo is its own display name, and that is its key,
/// as before. A label with userinfo is displayed redacted, and two labels that
/// differ only in their userinfo (two accounts on one host) redact to the same
/// display name while being two providers (SP-INT2 a50). Such a label is keyed
/// by its display name plus a fingerprint of the full label: a hash salted
/// per process, so it is stable across the chains of one process (the
/// rate-limit gate is shared) and says nothing about the credential. The
/// `reliability.api_keys` rotation instances carry the same label, so they
/// share their primary's key, which is what D-020 Q2 wants.
fn member_key(label: &str, display: &Arc<str>) -> Arc<str> {
    use std::hash::BuildHasher as _;
    static SALT: std::sync::LazyLock<std::collections::hash_map::RandomState> =
        std::sync::LazyLock::new(std::collections::hash_map::RandomState::new);
    if label == display.as_ref() {
        return Arc::clone(display);
    }
    Arc::from(format!("{display}#{:016x}", SALT.hash_one(label)))
}

/// The candidates a tool-schema refusal already ruled out, by member key
/// ([`member_key`]) and model.
///
/// The refusal is decided before transport from the provider's declaration for
/// the model, so every chain entry with the same label and model — the
/// `reliability.api_keys` rotation instances are such entries — would refuse
/// the same request again (D-020 Q2). A different provider (including one
/// that differs only in its URL userinfo), or a different model of the same
/// provider, may accept it and is still tried.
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

/// Failed-attempt lines kept per candidate for the final error. A request
/// that waits out a rate limit for hours makes an attempt a minute; only the
/// most recent lines of each candidate are kept, and the dropped ones are
/// counted. This bounds memory, never the wait.
const KEPT_LINES_PER_CANDIDATE: usize = 16;

/// Push `item` onto `items`, first dropping the oldest item that `same`
/// matches when [`KEPT_LINES_PER_CANDIDATE`] of them are already kept.
/// Returns whether an item was dropped.
fn push_recent<T>(items: &mut Vec<T>, item: T, same: impl Fn(&T) -> bool) -> bool {
    let kept = items.iter().filter(|kept| same(kept)).count();
    let dropped = kept >= KEPT_LINES_PER_CANDIDATE
        && items
            .iter()
            .position(|kept| same(kept))
            .map(|oldest| items.remove(oldest))
            .is_some();
    items.push(item);
    dropped
}

/// The failed attempts of one request, as listed in its final error: the
/// most recent lines of each candidate and a count of the dropped ones.
#[derive(Debug, Default)]
struct FailureLog {
    /// `(provider, model, line)`.
    lines: Vec<(String, String, String)>,
    dropped: usize,
}

impl FailureLog {
    const fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.dropped == 0
    }

    fn render(&self) -> String {
        let mut text = self
            .lines
            .iter()
            .map(|(_, _, line)| line.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if self.dropped > 0 {
            text = format!("{text}\n({} earlier failed attempts not listed)", self.dropped);
        }
        text
    }
}

fn push_failure(
    failures: &mut FailureLog,
    provider_name: &str,
    model: &str,
    attempt: u32,
    reason: &str,
    error_detail: &str,
) {
    let line = format!("provider={provider_name} model={model} attempt {attempt}: {reason}; error={error_detail}");
    let entry = (provider_name.to_owned(), model.to_owned(), line);
    if push_recent(&mut failures.lines, entry, |(provider, kept_model, _)| {
        provider == provider_name && kept_model == model
    }) {
        failures.dropped = failures.dropped.saturating_add(1);
    }
}

/// Record that `provider_name` could not be tried for `reason`, once per
/// distinct reason and at most [`KEPT_LINES_PER_CANDIDATE`] reasons per
/// provider (passes repeat them).
fn push_unavailable(unavailable: &mut Vec<(String, String)>, (provider_name, reason): (String, String)) {
    if unavailable
        .iter()
        .any(|(name, kept)| *name == provider_name && *kept == reason)
    {
        return;
    }
    let name = provider_name.clone();
    push_recent(unavailable, (provider_name, reason), |(kept, _)| *kept == name);
}

/// Record a failed attempt in the trace, keeping the most recent
/// [`KEPT_LINES_PER_CANDIDATE`] failed attempts of each candidate; the kept
/// ones keep their sequence numbers, so a gap shows what was dropped.
fn push_failed_attempt(attempts: &mut Vec<ProviderAttempt>, attempt: ProviderAttempt) {
    let (provider, model) = (attempt.provider.clone(), attempt.model.clone());
    push_recent(attempts, attempt, |kept| {
        kept.provider == provider && kept.model == model
    });
}

/// Build a `ProviderAttempt` record for a single (provider, model) call.
///
/// `error` is `Some` for a failed attempt (the error is classified via
/// [`classify_provider_error`] and its sanitized message truncated to 500
/// chars, mirroring `failed_for_decision`), `None` for a terminal success.
///
/// `seq` is a 1-based `u32` (FIX #4): `provider_retries` is an uncapped `u32`
/// in config, so the bounded failover space (model_chain × providers × retries)
/// can in principle exceed 255. A `u32` keeps every attempt index orderable and
/// the sequence complete, satisfying the P0-31 contract; `saturating_add` at the
/// call site is then effectively non-saturating in any realistic configuration.
fn build_attempt(
    seq: u32,
    provider_name: &str,
    model: &str,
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
        provider: provider_name.to_string(),
        model: model.to_string(),
        started_at,
        finished_at,
        status,
        error_class,
        error_message,
    }
}

// ── Resilient Provider Wrapper ────────────────────────────────────────────
// Three-level failover strategy: model chain → provider chain → retry loop.
//   Outer loop:  iterate model fallback chain (original model first, then
//                configured alternatives).
//   Middle loop: iterate registered providers in priority order.
//   Inner loop:  retry the same (provider, model) pair with exponential
//                backoff, rotating API keys on rate-limit errors.
// Loop invariant: `failures` keeps the most recent failed attempts of every
// candidate and counts the dropped ones, so the final error message gives
// operators a diagnostic trail however long the request waited.

/// Provider wrapper with retry, fallback, auth rotation, and model failover.
pub struct ReliableProvider {
    // Providers are stored as `Arc` so the streaming fallback driver can clone a
    // handle into a `'static` background task (the trait's streaming methods
    // return `'static` streams, so the driver cannot borrow `self`). Non-stream
    // call sites continue to use the providers via `Deref` to `dyn Provider`,
    // so behavior is unchanged for them.
    providers: Vec<ChainMember>,
    max_retries: u32,
    base_backoff_ms: u64,
    /// Per-model fallback chains: model_name → [fallback_model_1, fallback_model_2, ...]
    model_fallbacks: HashMap<String, Vec<String>>,
    /// Per-fallback G6/G7 facts for resolver-built chains. Direct unit-test
    /// construction leaves this absent.
    fallback_admission: Option<FallbackAdmission>,
    /// Providers filtered out at startup with reasons (invalid/missing credential/init failure).
    unavailable_providers: Vec<(String, String)>,
    /// Per-provider cool-down learned from upstream 429/502/503/504 responses.
    ///
    /// Chains built by [`create_provider_for`](super::create_provider_for)
    /// share the process-wide gate, so a 429 on one request defers every other
    /// in-flight request to the same provider. Chains constructed directly get
    /// a private gate, keeping unit tests isolated from one another.
    rate_limit_gate: Arc<RateLimitGate>,
    circuit_breaker: Option<(Arc<CircuitBreakerRegistry>, BreakerParams)>,
    circuit_lease: Option<Arc<ChainLease>>,
    /// `reliability.provider_wait_max_secs`: the most one request may wait
    /// out wait classes in all; `None` (the default) sets no limit.
    wait_limit: Option<std::time::Duration>,
}

impl ReliableProvider {
    /// Build a chain over `providers`, tried in order.
    ///
    /// Each name is the label the provider was configured under, and is
    /// stored with any URL userinfo redacted (`custom:http://[redacted]@host`).
    /// The chain only ever prints, logs, records or keys its cool-down by that
    /// name; the real URL, credential included, stays inside the provider's
    /// transport. Redacting here, once, is what keeps every failed-attempt
    /// line, the all-failed summary, every `tracing` field, the warmup log and
    /// every `ProviderAttempt` free of it.
    pub fn new(providers: Vec<(String, Box<dyn Provider>)>, max_retries: u32, base_backoff_ms: u64) -> Self {
        let providers = providers
            .into_iter()
            .map(|(label, provider)| {
                let name: Arc<str> = Arc::from(super::redact_endpoint_userinfo(&label));
                let key = member_key(&label, &name);
                ChainMember {
                    name,
                    key,
                    id: super::ProviderId::of(&label),
                    provider: Arc::from(provider),
                }
            })
            .collect();
        Self {
            providers,
            max_retries,
            base_backoff_ms: base_backoff_ms.max(50),
            model_fallbacks: HashMap::new(),
            fallback_admission: None,
            unavailable_providers: Vec::new(),
            rate_limit_gate: Arc::new(RateLimitGate::new()),
            circuit_breaker: None,
            circuit_lease: None,
            wait_limit: None,
        }
    }

    /// Limit the total time one request waits out rate limits, overloads,
    /// shared cool-downs and open circuits to `max_secs`
    /// (`reliability.provider_wait_max_secs`); `None` sets no limit.
    #[must_use]
    pub fn with_wait_limit(mut self, max_secs: Option<u64>) -> Self {
        self.wait_limit = max_secs.map(std::time::Duration::from_secs);
        self
    }

    /// The retry settings handed to the streaming driver.
    const fn retry_settings(&self) -> RetrySettings {
        RetrySettings {
            max_retries: self.max_retries,
            base_backoff_ms: self.base_backoff_ms,
            wait_limit: self.wait_limit,
        }
    }

    /// Share a rate-limit gate with other provider chains in this process.
    #[must_use]
    pub fn with_rate_limit_gate(mut self, gate: Arc<RateLimitGate>) -> Self {
        self.rate_limit_gate = gate;
        self
    }

    /// Attach process-local provider health protection and lease this chain's keys.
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

    /// Set per-model fallback chains.
    pub fn with_model_fallbacks(mut self, fallbacks: HashMap<String, Vec<String>>) -> Self {
        self.model_fallbacks = fallbacks;
        self
    }

    /// Attach the G6/G7 facts pinned by the resolver-built factory.
    #[must_use]
    pub(crate) fn with_fallback_admission(mut self, admission: FallbackAdmission) -> Self {
        self.fallback_admission = Some(admission);
        self
    }

    /// Attach provider availability failures captured during startup.
    ///
    /// Both the label and the reason are printed in the all-failed summary,
    /// and a reason may quote the label, so both are redacted like the chain's
    /// own names.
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

    /// Whether chain member `provider_name` may serve `model`.
    ///
    /// The route belongs to the chain's primary member. A self-hosted model
    /// server (llama.cpp) serves whatever repository it is configured for:
    /// on its own route any model (D-075); as a fallback member only a
    /// `model_fallbacks` entry that explicitly names a model repository, never
    /// the route's requested model and never a bare id or a `<provider>/…`
    /// model routed to another provider (D-076 N-1). Every other member keeps
    /// the model-prefix check; the primary serving the requested model uses
    /// the configured-model rule.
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
        // Redact labels before adding punctuation and diagnostic reasons: a
        // credential-shaped query value followed by ':' can otherwise consume
        // the reason as another credential pair in the assembled message.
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
            "All providers/models failed for this model request (earlier requests in the same turn are unaffected). Available providers: [{}]. Unavailable providers: {}. Attempts:\n{}",
            available,
            unavailable_text,
            failures.render()
        );
        if self.circuit_breaker.is_some() {
            crate::security::redaction::redact_provider_text(&message)
        } else {
            message
        }
    }

    /// Build the list of models to try: [original, fallback1, fallback2, ...]
    fn model_chain<'a>(&'a self, model: &'a str) -> Vec<&'a str> {
        let mut chain = vec![model];
        if let Some(fallbacks) = self.model_fallbacks.get(model) {
            chain.extend(fallbacks.iter().map(|s| s.as_str()));
        }
        chain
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
}

#[async_trait]
impl Provider for ReliableProvider {
    fn accounting_targets(&self, model: &str) -> Option<super::AccountingTargets> {
        let mut targets = super::AccountingTargets::empty();
        for current_model in self.model_chain(model) {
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
            for current_model in self.model_chain(model) {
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
        // A failover chain may land on any viable provider. Advertise only the
        // intersection so a later fallback cannot silently lose a requirement.
        matched.fold(first, |current, next| ProviderCapabilities {
            native_tool_calling: current.native_tool_calling && next.native_tool_calling,
            vision: current.vision && next.vision,
        })
    }

    /// Forward the dialect of the providers in the chain.
    ///
    /// Without this override the chain inherits the trait default `Raw`, and a
    /// Gemini turn behind a failover chain is validated against the twenty
    /// keywords `clean_for_gemini` removed on the way out — rejecting calls the
    /// model was never shown the constraints for.
    ///
    /// A chain whose members all declare one dialect resolves to it exactly.
    /// A mixed chain resolves to `Raw` (see
    /// [`unanimous_dialect`](super::traits::unanimous_dialect)).
    fn tool_schema_dialect(&self) -> crate::tools::ToolSchemaDialect {
        super::traits::unanimous_dialect(
            self.providers
                .iter()
                .map(|member| member.provider.tool_schema_dialect()),
        )
    }

    /// The dialect of every (member, model) pair that may serve `model`:
    /// each member for `model` and for each of its model fallbacks. Exact
    /// when they agree, `Raw` when they do not.
    fn tool_schema_dialect_for(&self, model: &str) -> crate::tools::ToolSchemaDialect {
        let models = self.model_chain(model);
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

    /// The member that served: its own dialect for `model`.
    ///
    /// `member` is matched against the unique member keys first, so two
    /// members whose labels differ only in their password answer for
    /// themselves (D-068 (2)); a display name is matched as before, for a
    /// trace that carries no member key.
    fn tool_schema_dialect_of_member(&self, member: &str, model: &str) -> Option<crate::tools::ToolSchemaDialect> {
        self.providers
            .iter()
            .find(|candidate| &*candidate.key == member)
            .or_else(|| self.providers.iter().find(|candidate| &*candidate.name == member))
            .map(|candidate| candidate.provider.tool_schema_dialect_for(model))
    }

    async fn warmup(&self) -> anyhow::Result<()> {
        for ChainMember { name, provider, .. } in &self.providers {
            tracing::info!(provider = %redact_provider_text(name), "Warming up provider connection pool");
            if provider.warmup().await.is_err() {
                tracing::warn!(provider = %redact_provider_text(name), "Warmup failed (non-fatal)");
            }
        }
        Ok(())
    }

    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let models = self.model_chain(model);
        let mut failures = FailureLog::default();
        let mut runtime_unavailable = Vec::new();

        // Outer: model fallback chain. Middle: provider priority. Inner: retries.
        // Each iteration: attempt one (provider, model) call. On success, return
        // immediately. On non-retryable error, break to next provider. On
        // retryable error, sleep with exponential backoff and retry.
        let mut passes = ChainPasses::new(self.wait_limit);
        loop {
            for (model_index, current_model) in models.iter().enumerate() {
                for (
                    provider_index,
                    ChainMember {
                        name: provider_name,
                        key: member_key,
                        id: provider_id,
                        provider,
                    },
                ) in self.providers.iter().enumerate()
                {
                    if !passes.includes((model_index, provider_index)) {
                        continue;
                    }
                    if !self.provider_model_compatible(provider_name, current_model, model) {
                        push_unavailable(
                            &mut runtime_unavailable,
                            (
                                provider_name.to_string(),
                                format!("model '{current_model}' not compatible with provider"),
                            ),
                        );
                        continue;
                    }
                    if let Some(refusal) = self.fallback_refusal(provider_id, provider_name, current_model, false) {
                        push_unavailable(
                            &mut runtime_unavailable,
                            (provider_name.to_string(), refusal.to_string()),
                        );
                        continue;
                    }

                    if !failures.is_empty() {
                        notice_fallback(provider_name, current_model);
                    }
                    let mut backoff_ms = self.base_backoff_ms;
                    // Tracks whether this candidate was ever throttled, so recovery
                    // and give-up can be reported separately from ordinary errors.
                    let mut rate_limited_seen = false;

                    let target = WaitTarget {
                        provider_name,
                        gate_key: member_key,
                        model: current_model,
                        candidate: (model_index, provider_index),
                    };
                    let standing = passes.standing(
                        target.candidate,
                        model_index + 1 == models.len() && provider_index + 1 == self.providers.len(),
                    );
                    let mut retries = RetryCounts::default();
                    // The failure kind this candidate was left with, with the
                    // attempts made up to that failure.
                    let mut exhausted = None;
                    for attempt in 0..UNBOUNDED_ATTEMPTS {
                        // The shared cool-down is waited out before the circuit
                        // is asked, so no attempt permit is held while waiting.
                        self.await_rate_limit_gate(&mut passes, provider_name, member_key, current_model)
                            .await
                            .map_err(|limit| self.wait_limit_failure(limit, &failures))?;
                        let permit = match self.admit_circuit(member_key) {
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
                                    (provider_name.to_string(), circuit_reason(ms)),
                                );
                                break;
                            }
                        };
                        match notice_while(
                            &candidate_label(provider_name, current_model),
                            provider.chat_with_system(system_prompt, message, current_model, temperature),
                        )
                        .await
                        {
                            Ok(resp) => {
                                complete_circuit(permit, BreakerOutcome::Answered);
                                if attempt > 0 || *current_model != model {
                                    tracing::info!(
                                        provider = %redact_provider_text(provider_name),
                                        model = *current_model,
                                        attempt,
                                        original_model = model,
                                        "Provider recovered (failover/retry)"
                                    );
                                }
                                if rate_limited_seen {
                                    rate_limit::record_recovered(provider_name);
                                }
                                return Ok(resp);
                            }
                            Err(e) => {
                                complete_circuit(permit, buffered_breaker_outcome(&e));
                                let non_retryable_rate_limit = is_non_retryable_rate_limit(&e);
                                let non_retryable = is_non_retryable(&e) || non_retryable_rate_limit;
                                let rate_limited = is_rate_limited(&e);
                                let failure_reason = failure_reason(rate_limited, non_retryable);
                                let error_detail = compact_error_detail(&e);
                                rate_limited_seen = rate_limited_seen || (rate_limited && !non_retryable);

                                let kind = retry_kind(&e);
                                push_failure(
                                    &mut failures,
                                    provider_name,
                                    current_model,
                                    attempt + 1,
                                    failure_reason,
                                    &error_detail,
                                );

                                if non_retryable {
                                    tracing::warn!(
                                        provider = %redact_provider_text(provider_name),
                                        model = *current_model,
                                        error = %error_detail,
                                        "Non-retryable error, moving on"
                                    );

                                    if crate::recovery::overflow::is_context_overflow_error(&e) {
                                        anyhow::bail!(
                                            "Request exceeds model context window; retries and fallbacks were skipped. Attempts:\n{}",
                                            failures.render()
                                        );
                                    }

                                    break;
                                }

                                let ctx = RetryContext {
                                    target: &target,
                                    attempt: retries.taken(kind).saturating_add(1),
                                    failure_reason,
                                    error_detail: &error_detail,
                                    rate_limited,
                                    kind,
                                    hint_ms: parse_retry_after_ms(&e),
                                };
                                if retries.may_retry(kind, self.max_retries, standing, ctx.hint_ms) {
                                    retries.record(kind);
                                    self.wait_before_retry(&mut passes, &ctx, backoff_ms, &e)
                                        .await
                                        .map_err(|limit| self.wait_limit_failure(limit, &failures))?;
                                    backoff_ms = (backoff_ms.saturating_mul(2)).min(10_000);
                                } else {
                                    exhausted = Some((kind, attempt + 1));
                                    if kind.is_wait_class() {
                                        self.leave_for_pass(&mut passes, &ctx, backoff_ms);
                                    }
                                    break;
                                }
                            }
                        }
                    }

                    log_candidate_left(provider_name, current_model, exhausted, passes.waits(target.candidate));
                    tracing::warn!(
                        provider = %redact_provider_text(provider_name),
                        model = *current_model,
                        "Exhausted retries, trying next provider/model"
                    );
                }

                if *current_model != model {
                    tracing::warn!(
                        original_model = model,
                        fallback_model = *current_model,
                        "Model fallback exhausted all providers, trying next fallback model"
                    );
                }
            }
            if !self
                .wait_for_next_pass(&mut passes, &models)
                .await
                .map_err(|limit| self.wait_limit_failure(limit, &failures))?
            {
                break;
            }
        }

        anyhow::bail!(self.all_failed_message(&failures, &runtime_unavailable))
    }

    async fn chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        let models = self.model_chain(model);
        let mut failures = FailureLog::default();
        let mut runtime_unavailable = Vec::new();

        let mut passes = ChainPasses::new(self.wait_limit);
        loop {
            for (model_index, current_model) in models.iter().enumerate() {
                for (
                    provider_index,
                    ChainMember {
                        name: provider_name,
                        key: member_key,
                        id: provider_id,
                        provider,
                    },
                ) in self.providers.iter().enumerate()
                {
                    if !passes.includes((model_index, provider_index)) {
                        continue;
                    }
                    if !self.provider_model_compatible(provider_name, current_model, model) {
                        push_unavailable(
                            &mut runtime_unavailable,
                            (
                                provider_name.to_string(),
                                format!("model '{current_model}' not compatible with provider"),
                            ),
                        );
                        continue;
                    }
                    if let Some(refusal) = self.fallback_refusal(provider_id, provider_name, current_model, false) {
                        push_unavailable(
                            &mut runtime_unavailable,
                            (provider_name.to_string(), refusal.to_string()),
                        );
                        continue;
                    }

                    if !failures.is_empty() {
                        notice_fallback(provider_name, current_model);
                    }
                    let mut backoff_ms = self.base_backoff_ms;
                    // Tracks whether this candidate was ever throttled, so recovery
                    // and give-up can be reported separately from ordinary errors.
                    let mut rate_limited_seen = false;

                    let target = WaitTarget {
                        provider_name,
                        gate_key: member_key,
                        model: current_model,
                        candidate: (model_index, provider_index),
                    };
                    let standing = passes.standing(
                        target.candidate,
                        model_index + 1 == models.len() && provider_index + 1 == self.providers.len(),
                    );
                    let mut retries = RetryCounts::default();
                    // The failure kind this candidate was left with, with the
                    // attempts made up to that failure.
                    let mut exhausted = None;
                    for attempt in 0..UNBOUNDED_ATTEMPTS {
                        // The shared cool-down is waited out before the circuit
                        // is asked, so no attempt permit is held while waiting.
                        self.await_rate_limit_gate(&mut passes, provider_name, member_key, current_model)
                            .await
                            .map_err(|limit| self.wait_limit_failure(limit, &failures))?;
                        let permit = match self.admit_circuit(member_key) {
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
                                    (provider_name.to_string(), circuit_reason(ms)),
                                );
                                break;
                            }
                        };
                        match notice_while(
                            &candidate_label(provider_name, current_model),
                            provider.chat_with_history(messages, current_model, temperature),
                        )
                        .await
                        {
                            Ok(resp) => {
                                complete_circuit(permit, BreakerOutcome::Answered);
                                if attempt > 0 || *current_model != model {
                                    tracing::info!(
                                        provider = %redact_provider_text(provider_name),
                                        model = *current_model,
                                        attempt,
                                        original_model = model,
                                        "Provider recovered (failover/retry)"
                                    );
                                }
                                if rate_limited_seen {
                                    rate_limit::record_recovered(provider_name);
                                }
                                return Ok(resp);
                            }
                            Err(e) => {
                                complete_circuit(permit, buffered_breaker_outcome(&e));
                                let non_retryable_rate_limit = is_non_retryable_rate_limit(&e);
                                let non_retryable = is_non_retryable(&e) || non_retryable_rate_limit;
                                let rate_limited = is_rate_limited(&e);
                                let failure_reason = failure_reason(rate_limited, non_retryable);
                                let error_detail = compact_error_detail(&e);
                                rate_limited_seen = rate_limited_seen || (rate_limited && !non_retryable);

                                let kind = retry_kind(&e);
                                push_failure(
                                    &mut failures,
                                    provider_name,
                                    current_model,
                                    attempt + 1,
                                    failure_reason,
                                    &error_detail,
                                );

                                if non_retryable {
                                    tracing::warn!(
                                        provider = %redact_provider_text(provider_name),
                                        model = *current_model,
                                        error = %error_detail,
                                        "Non-retryable error, moving on"
                                    );

                                    if crate::recovery::overflow::is_context_overflow_error(&e) {
                                        anyhow::bail!(
                                            "Request exceeds model context window; retries and fallbacks were skipped. Attempts:\n{}",
                                            failures.render()
                                        );
                                    }

                                    break;
                                }

                                let ctx = RetryContext {
                                    target: &target,
                                    attempt: retries.taken(kind).saturating_add(1),
                                    failure_reason,
                                    error_detail: &error_detail,
                                    rate_limited,
                                    kind,
                                    hint_ms: parse_retry_after_ms(&e),
                                };
                                if retries.may_retry(kind, self.max_retries, standing, ctx.hint_ms) {
                                    retries.record(kind);
                                    self.wait_before_retry(&mut passes, &ctx, backoff_ms, &e)
                                        .await
                                        .map_err(|limit| self.wait_limit_failure(limit, &failures))?;
                                    backoff_ms = (backoff_ms.saturating_mul(2)).min(10_000);
                                } else {
                                    exhausted = Some((kind, attempt + 1));
                                    if kind.is_wait_class() {
                                        self.leave_for_pass(&mut passes, &ctx, backoff_ms);
                                    }
                                    break;
                                }
                            }
                        }
                    }

                    log_candidate_left(provider_name, current_model, exhausted, passes.waits(target.candidate));
                    tracing::warn!(
                        provider = %redact_provider_text(provider_name),
                        model = *current_model,
                        "Exhausted retries, trying next provider/model"
                    );
                }
            }
            if !self
                .wait_for_next_pass(&mut passes, &models)
                .await
                .map_err(|limit| self.wait_limit_failure(limit, &failures))?
            {
                break;
            }
        }

        anyhow::bail!(self.all_failed_message(&failures, &runtime_unavailable))
    }

    async fn chat(&self, request: ChatRequest<'_>, model: &str, temperature: f64) -> anyhow::Result<ChatResponse> {
        // Thin shell over `chat_traced`: the structured chat path runs the full
        // failover loop in `chat_traced` and discards the trace here. The
        // `Provider` trait signature is preserved so every existing caller is
        // unaffected (FIX-P0-30/31).
        Ok(self.chat_traced(request, model, temperature).await?.response)
    }

    /// Structured chat that returns the real failover trace.
    ///
    /// FIX-P0-30 / FIX-P0-31: this is the single source of the non-streaming
    /// three-level failover loop (model chain × provider × retry). It records a
    /// `ProviderAttempt` for **every** failed attempt and a terminal `Success`
    /// attempt, and reports the provider/model that *actually* served the
    /// request (rather than the routed `decision.selected.model`).
    async fn chat_traced(&self, request: ChatRequest<'_>, model: &str, temperature: f64) -> anyhow::Result<ChatTrace> {
        let models = self.model_chain(model);
        let mut failures = FailureLog::default();
        let mut runtime_unavailable = Vec::new();
        let mut attempts: Vec<ProviderAttempt> = Vec::new();
        // `seq` counts every recorded attempt (1-based after the first
        // increment). FIX #4: `u32` so the sequence stays complete and orderable
        // even when an uncapped `provider_retries` pushes the bounded failover
        // space past 255; `saturating_add` is then effectively non-saturating.
        let mut seq: u32 = 0;
        let mut refused = RefusedCandidates::default();
        // The chain is reported as refused only when every attempt it made
        // was refused (SP-INT2 a52, D-069 L-1): if any tried candidate failed
        // for another reason (a 503, say), that failure class is what the
        // caller reports, since sending again may then succeed.
        let mut chain_refusal: Option<super::ToolSchemaRefusalError> = None;
        let mut every_failure_refused = true;

        let mut passes = ChainPasses::new(self.wait_limit);
        loop {
            for (model_index, current_model) in models.iter().enumerate() {
                for (
                    provider_index,
                    ChainMember {
                        name: provider_name,
                        key: member_key,
                        id: provider_id,
                        provider,
                    },
                ) in self.providers.iter().enumerate()
                {
                    if !passes.includes((model_index, provider_index)) {
                        continue;
                    }
                    if !self.provider_model_compatible(provider_name, current_model, model) {
                        push_unavailable(
                            &mut runtime_unavailable,
                            (
                                provider_name.to_string(),
                                format!("model '{current_model}' not compatible with provider"),
                            ),
                        );
                        continue;
                    }
                    if let Some(refusal) = self.fallback_refusal(
                        provider_id,
                        provider_name,
                        current_model,
                        request.tools.is_some_and(|tools| !tools.is_empty()),
                    ) {
                        push_unavailable(
                            &mut runtime_unavailable,
                            (provider_name.to_string(), refusal.to_string()),
                        );
                        continue;
                    }
                    if refused.contains(member_key, current_model) {
                        continue;
                    }

                    if !failures.is_empty() {
                        notice_fallback(provider_name, current_model);
                    }
                    let mut backoff_ms = self.base_backoff_ms;
                    // Tracks whether this candidate was ever throttled, so recovery
                    // and give-up can be reported separately from ordinary errors.
                    let mut rate_limited_seen = false;

                    let target = WaitTarget {
                        provider_name,
                        gate_key: member_key,
                        model: current_model,
                        candidate: (model_index, provider_index),
                    };
                    let standing = passes.standing(
                        target.candidate,
                        model_index + 1 == models.len() && provider_index + 1 == self.providers.len(),
                    );
                    let mut retries = RetryCounts::default();
                    // The failure kind this candidate was left with, with the
                    // attempts made up to that failure.
                    let mut exhausted = None;
                    for attempt in 0..UNBOUNDED_ATTEMPTS {
                        super::attempt_accounting::ensure_supported(provider.as_ref())?;
                        // The shared cool-down is waited out before the circuit
                        // is asked, so no attempt permit is held while waiting.
                        self.await_rate_limit_gate(&mut passes, provider_name, member_key, current_model)
                            .await
                            .map_err(|limit| self.wait_limit_failure(limit, &failures))?;
                        let permit = match self.admit_circuit(member_key) {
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
                                    (provider_name.to_string(), circuit_reason(ms)),
                                );
                                break;
                            }
                        };
                        let attempt_started_at = chrono::Utc::now();
                        match notice_while(
                            &candidate_label(provider_name, current_model),
                            provider.chat_traced(request, current_model, temperature),
                        )
                        .await
                        {
                            Ok(trace) => {
                                complete_circuit(permit, BreakerOutcome::Answered);
                                if attempt > 0 || *current_model != model {
                                    tracing::info!(
                                        provider = %redact_provider_text(provider_name),
                                        model = *current_model,
                                        attempt,
                                        original_model = model,
                                        "Provider recovered (failover/retry)"
                                    );
                                }
                                if rate_limited_seen {
                                    rate_limit::record_recovered(provider_name);
                                }
                                seq = seq.saturating_add(1);
                                attempts.push(build_attempt(
                                    seq,
                                    provider_name,
                                    current_model,
                                    attempt_started_at,
                                    chrono::Utc::now(),
                                    None,
                                ));
                                return Ok(ChatTrace {
                                    response: trace.response,
                                    attempts,
                                    final_provider: provider_name.to_string(),
                                    final_model: (*current_model).to_string(),
                                    served_member: Some(member_key.to_string()),
                                    tokens_used: trace.tokens_used,
                                });
                            }
                            Err(e) => {
                                complete_circuit(permit, buffered_breaker_outcome(&e));
                                if super::attempt_accounting::is_local_refusal(&e) {
                                    return Err(e);
                                }
                                let non_retryable_rate_limit = is_non_retryable_rate_limit(&e);
                                let non_retryable = is_non_retryable(&e) || non_retryable_rate_limit;
                                let rate_limited = is_rate_limited(&e);
                                let failure_reason = failure_reason(rate_limited, non_retryable);
                                let error_detail = compact_error_detail(&e);
                                rate_limited_seen = rate_limited_seen || (rate_limited && !non_retryable);
                                let failure_refusal = e
                                    .chain()
                                    .find_map(|cause| cause.downcast_ref::<super::ToolSchemaRefusalError>());
                                match failure_refusal {
                                    Some(refusal) => {
                                        chain_refusal.get_or_insert_with(|| refusal.clone());
                                    }
                                    None => every_failure_refused = false,
                                }

                                let kind = retry_kind(&e);
                                push_failure(
                                    &mut failures,
                                    provider_name,
                                    current_model,
                                    attempt + 1,
                                    failure_reason,
                                    &error_detail,
                                );
                                seq = seq.saturating_add(1);
                                push_failed_attempt(
                                    &mut attempts,
                                    build_attempt(
                                        seq,
                                        provider_name,
                                        current_model,
                                        attempt_started_at,
                                        chrono::Utc::now(),
                                        Some(&e),
                                    ),
                                );

                                if non_retryable {
                                    tracing::warn!(
                                        provider = %redact_provider_text(provider_name),
                                        model = *current_model,
                                        error = %error_detail,
                                        "Non-retryable error, moving on"
                                    );

                                    if crate::recovery::overflow::is_context_overflow_error(&e) {
                                        anyhow::bail!(
                                            "Request exceeds model context window; retries and fallbacks were skipped. Attempts:\n{}",
                                            failures.render()
                                        );
                                    }

                                    if failure_refusal.is_some() {
                                        refused.insert(member_key, current_model);
                                    }

                                    break;
                                }

                                let ctx = RetryContext {
                                    target: &target,
                                    attempt: retries.taken(kind).saturating_add(1),
                                    failure_reason,
                                    error_detail: &error_detail,
                                    rate_limited,
                                    kind,
                                    hint_ms: parse_retry_after_ms(&e),
                                };
                                if retries.may_retry(kind, self.max_retries, standing, ctx.hint_ms) {
                                    retries.record(kind);
                                    self.wait_before_retry(&mut passes, &ctx, backoff_ms, &e)
                                        .await
                                        .map_err(|limit| self.wait_limit_failure(limit, &failures))?;
                                    backoff_ms = (backoff_ms.saturating_mul(2)).min(10_000);
                                } else {
                                    exhausted = Some((kind, attempt + 1));
                                    if kind.is_wait_class() {
                                        self.leave_for_pass(&mut passes, &ctx, backoff_ms);
                                    }
                                    break;
                                }
                            }
                        }
                    }

                    log_candidate_left(provider_name, current_model, exhausted, passes.waits(target.candidate));
                    tracing::warn!(
                        provider = %redact_provider_text(provider_name),
                        model = *current_model,
                        "Exhausted retries, trying next provider/model"
                    );
                }
            }
            if !self
                .wait_for_next_pass(&mut passes, &models)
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
        // FIX-P0-30/31: build the outcome from the real trace so the recorded
        // final_provider/final_model and attempt sequence reflect what actually
        // executed, and the status distinguishes a clean Success from a
        // retry/provider/model FallbackSuccess.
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
            // Single chat call: no earlier-turn fallback to fold in.
            false,
            trace.tokens_used,
        );
        Ok((trace.response, outcome))
    }

    fn supports_native_tools(&self) -> bool {
        self.providers
            .iter()
            .any(|member| member.provider.supports_native_tools())
    }

    fn supports_vision(&self) -> bool {
        self.providers.iter().any(|member| member.provider.supports_vision())
    }

    async fn chat_with_tools(
        &self,
        messages: &[ChatMessage],
        tools: &[serde_json::Value],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<ChatResponse> {
        let models = self.model_chain(model);
        let mut failures = FailureLog::default();
        let mut runtime_unavailable = Vec::new();

        let mut passes = ChainPasses::new(self.wait_limit);
        loop {
            for (model_index, current_model) in models.iter().enumerate() {
                for (
                    provider_index,
                    ChainMember {
                        name: provider_name,
                        key: member_key,
                        id: provider_id,
                        provider,
                    },
                ) in self.providers.iter().enumerate()
                {
                    if !passes.includes((model_index, provider_index)) {
                        continue;
                    }
                    if !self.provider_model_compatible(provider_name, current_model, model) {
                        push_unavailable(
                            &mut runtime_unavailable,
                            (
                                provider_name.to_string(),
                                format!("model '{current_model}' not compatible with provider"),
                            ),
                        );
                        continue;
                    }
                    if let Some(refusal) =
                        self.fallback_refusal(provider_id, provider_name, current_model, !tools.is_empty())
                    {
                        push_unavailable(
                            &mut runtime_unavailable,
                            (provider_name.to_string(), refusal.to_string()),
                        );
                        continue;
                    }

                    if !failures.is_empty() {
                        notice_fallback(provider_name, current_model);
                    }
                    let mut backoff_ms = self.base_backoff_ms;
                    // Tracks whether this candidate was ever throttled, so recovery
                    // and give-up can be reported separately from ordinary errors.
                    let mut rate_limited_seen = false;

                    let target = WaitTarget {
                        provider_name,
                        gate_key: member_key,
                        model: current_model,
                        candidate: (model_index, provider_index),
                    };
                    let standing = passes.standing(
                        target.candidate,
                        model_index + 1 == models.len() && provider_index + 1 == self.providers.len(),
                    );
                    let mut retries = RetryCounts::default();
                    // The failure kind this candidate was left with, with the
                    // attempts made up to that failure.
                    let mut exhausted = None;
                    for attempt in 0..UNBOUNDED_ATTEMPTS {
                        // The shared cool-down is waited out before the circuit
                        // is asked, so no attempt permit is held while waiting.
                        self.await_rate_limit_gate(&mut passes, provider_name, member_key, current_model)
                            .await
                            .map_err(|limit| self.wait_limit_failure(limit, &failures))?;
                        let permit = match self.admit_circuit(member_key) {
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
                                    (provider_name.to_string(), circuit_reason(ms)),
                                );
                                break;
                            }
                        };
                        match notice_while(
                            &candidate_label(provider_name, current_model),
                            provider.chat_with_tools(messages, tools, current_model, temperature),
                        )
                        .await
                        {
                            Ok(resp) => {
                                complete_circuit(permit, BreakerOutcome::Answered);
                                if attempt > 0 || *current_model != model {
                                    tracing::info!(
                                        provider = %redact_provider_text(provider_name),
                                        model = *current_model,
                                        attempt,
                                        original_model = model,
                                        "Provider recovered (failover/retry)"
                                    );
                                }
                                if rate_limited_seen {
                                    rate_limit::record_recovered(provider_name);
                                }
                                return Ok(resp);
                            }
                            Err(e) => {
                                complete_circuit(permit, buffered_breaker_outcome(&e));
                                let non_retryable_rate_limit = is_non_retryable_rate_limit(&e);
                                let non_retryable = is_non_retryable(&e) || non_retryable_rate_limit;
                                let rate_limited = is_rate_limited(&e);
                                let failure_reason = failure_reason(rate_limited, non_retryable);
                                let error_detail = compact_error_detail(&e);
                                rate_limited_seen = rate_limited_seen || (rate_limited && !non_retryable);

                                let kind = retry_kind(&e);
                                push_failure(
                                    &mut failures,
                                    provider_name,
                                    current_model,
                                    attempt + 1,
                                    failure_reason,
                                    &error_detail,
                                );

                                if non_retryable {
                                    tracing::warn!(
                                        provider = %redact_provider_text(provider_name),
                                        model = *current_model,
                                        error = %error_detail,
                                        "Non-retryable error, moving on"
                                    );

                                    if crate::recovery::overflow::is_context_overflow_error(&e) {
                                        anyhow::bail!(
                                            "Request exceeds model context window; retries and fallbacks were skipped. Attempts:\n{}",
                                            failures.render()
                                        );
                                    }

                                    break;
                                }

                                let ctx = RetryContext {
                                    target: &target,
                                    attempt: retries.taken(kind).saturating_add(1),
                                    failure_reason,
                                    error_detail: &error_detail,
                                    rate_limited,
                                    kind,
                                    hint_ms: parse_retry_after_ms(&e),
                                };
                                if retries.may_retry(kind, self.max_retries, standing, ctx.hint_ms) {
                                    retries.record(kind);
                                    self.wait_before_retry(&mut passes, &ctx, backoff_ms, &e)
                                        .await
                                        .map_err(|limit| self.wait_limit_failure(limit, &failures))?;
                                    backoff_ms = (backoff_ms.saturating_mul(2)).min(10_000);
                                } else {
                                    exhausted = Some((kind, attempt + 1));
                                    if kind.is_wait_class() {
                                        self.leave_for_pass(&mut passes, &ctx, backoff_ms);
                                    }
                                    break;
                                }
                            }
                        }
                    }

                    log_candidate_left(provider_name, current_model, exhausted, passes.waits(target.candidate));
                    tracing::warn!(
                        provider = %redact_provider_text(provider_name),
                        model = *current_model,
                        "Exhausted retries, trying next provider/model"
                    );
                }
            }
            if !self
                .wait_for_next_pass(&mut passes, &models)
                .await
                .map_err(|limit| self.wait_limit_failure(limit, &failures))?
            {
                break;
            }
        }

        anyhow::bail!(self.all_failed_message(&failures, &runtime_unavailable))
    }

    fn supports_streaming(&self) -> bool {
        self.providers.iter().any(|member| member.provider.supports_streaming())
    }

    /// Stream with full failover parity to the non-streaming path.
    ///
    /// Mirrors the non-streaming model_chain × provider failover: each candidate
    /// (model, streaming-capable provider) is attempted in order. If a candidate
    /// fails *before emitting any content*, the failure is classified
    /// ([`classify_stream_error`]) and — when it is recoverable (retryable /
    /// rate-limited / context-overflow on a non-last model) — the driver falls
    /// back to the next candidate. Once a candidate has emitted content, its
    /// output is forwarded verbatim and a later error is surfaced as-is (we never
    /// silently switch providers mid-content, which would corrupt the response).
    fn stream_chat_with_history(
        &self,
        messages: &[ChatMessage],
        model: &str,
        temperature: f64,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let attempts = self.streaming_attempts(model, &options);
        if attempts.is_empty() {
            return no_streaming_provider_stream();
        }
        let messages: Vec<ChatMessage> = messages.to_vec();
        drive_streaming_fallback(
            attempts,
            temperature,
            options,
            self.retry_settings(),
            Arc::clone(&self.rate_limit_gate),
            move |provider, model, temperature, options| {
                provider.stream_chat_with_history(&messages, model, temperature, options)
            },
        )
    }

    fn stream_chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: f64,
        options: StreamOptions,
    ) -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
        let attempts = self.streaming_attempts(model, &options);
        if attempts.is_empty() {
            return no_streaming_provider_stream();
        }
        let system_prompt: Option<String> = system_prompt.map(ToString::to_string);
        let message: String = message.to_string();
        drive_streaming_fallback(
            attempts,
            temperature,
            options,
            self.retry_settings(),
            Arc::clone(&self.rate_limit_gate),
            move |provider, model, temperature, options| {
                provider.stream_chat_with_system(system_prompt.as_deref(), &message, model, temperature, options)
            },
        )
    }
}

impl ReliableProvider {
    /// Build the ordered list of streaming attempts: model_chain × streaming-capable,
    /// model-compatible providers. Empty when streaming is disabled or unsupported.
    fn streaming_attempts(&self, model: &str, options: &StreamOptions) -> Vec<StreamAttempt> {
        if !options.enabled {
            return Vec::new();
        }
        let mut attempts = Vec::new();
        for current_model in self.model_chain(model) {
            for ChainMember {
                name: provider_name,
                key: member_key,
                id: provider_id,
                provider,
            } in &self.providers
            {
                if !provider.supports_streaming() {
                    continue;
                }
                if !self.provider_model_compatible(provider_name, current_model, model) {
                    continue;
                }
                if self
                    .fallback_refusal(
                        provider_id,
                        provider_name,
                        current_model,
                        options.tools.as_ref().is_some_and(|tools| !tools.is_empty()),
                    )
                    .is_some()
                {
                    continue;
                }
                attempts.push(StreamAttempt {
                    provider_name: Arc::clone(provider_name),
                    member_key: Arc::clone(member_key),
                    provider: Arc::clone(provider),
                    circuit_breaker: self.circuit_breaker.clone(),
                    _lease: self.circuit_lease.clone(),
                    model: current_model.to_string(),
                });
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

/// The error for a content-filter stop reported by `provider`.
pub(crate) fn content_filter_stop(provider: &str, detail: &str) -> super::traits::StreamError {
    super::traits::StreamError::Provider(format!("{CONTENT_FILTER_STOP_PREFIX} ({provider}): {detail}"))
}

/// The error for a streamed tool-call index above `max`.
pub(crate) fn tool_call_index_over_limit(provider: &str, index: usize, max: usize) -> super::traits::StreamError {
    super::traits::StreamError::InvalidSse(format!(
        "{TOOL_CALL_INDEX_LIMIT_PREFIX} ({provider}): index {index} exceeds the supported maximum {max}"
    ))
}

/// The error for an in-stream `{"error": {...}}` object reported by `provider`.
///
/// The label comes from `type`, else `code` (a string code without its JSON
/// quotes), and is limited to 64 identifier characters; the message is capped
/// at 300 characters. A `code`/`type` of `content_filter` or
/// `content_policy_violation` is a content-filter stop.
pub(crate) fn in_stream_error_object(
    provider: &str,
    kind: Option<String>,
    code: Option<serde_json::Value>,
    message: Option<String>,
) -> super::traits::StreamError {
    let code = code.map(|code| match code {
        serde_json::Value::String(code) => code,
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
        super::traits::StreamError::Provider(format!("{provider} stream error ({label}): {message}"))
    }
}

/// Error stream returned when no streaming-capable provider is available.
fn no_streaming_provider_stream() -> stream::BoxStream<'static, StreamResult<StreamChunk>> {
    stream::once(async move {
        Err(super::traits::StreamError::Provider(
            "No provider supports streaming".to_string(),
        ))
    })
    .boxed()
}

#[cfg(test)]
mod tests;

/// Test support for the "release the connection when nobody reads the
/// stream" probes: a loopback SSE stub that sends one record and then nothing,
/// and reports when the server lets go of that response.
#[cfg(test)]
pub(crate) mod stream_release_probe {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// Serve `first` at `path` as `text/event-stream`, then stay silent
    /// forever. The returned flag turns true when the response body is dropped,
    /// i.e. when the client closed the connection.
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

    /// A raw TCP server that accepts connections, reads whatever arrives and
    /// never answers: no status line, no headers. Returns the base URL and
    /// the counts of accepted and client-closed connections.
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

    /// Wait up to five seconds for the server to see its response released.
    pub(crate) async fn wait_released(released: &AtomicBool) -> bool {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !released.load(Ordering::SeqCst) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        released.load(Ordering::SeqCst)
    }
}
