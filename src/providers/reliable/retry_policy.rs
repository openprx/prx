//! Retry decisions, wait schedules and chain passes for the reliable provider.
//!
//! A failed attempt is retried on the same candidate by its [`RetryKind`].
//! Ordinary errors get the chain's `max_retries`. Rate limits (HTTP 429) and
//! overloads (HTTP 502, 503, 504 or 529, or an overloaded body) are wait
//! classes: a reason to wait, never a reason to fail. While another candidate
//! can still take the request, a wait class gets at most
//! [`SHORT_WAIT_RETRIES`] short retries before the chain moves on, and the
//! chain comes back to it on a later pass ([`ChainPasses`]); the only
//! candidate left is retried without a count. `max_retries = 0` turns every
//! retry off, wait classes and later passes included. No wait is longer than
//! `provider_stall_secs` ([`hint_over_wait_cap`]): the wait schedule stops
//! there, and a `Retry-After` past it gives the candidate up for the request.

use crate::providers::retry_notice::ProviderWaitClass;
use crate::security::redaction::redact_provider_text;
use std::time::Duration;
use tokio::time::Instant;

/// In-place retries a wait class gets while another candidate can still take
/// the request.
const SHORT_WAIT_RETRIES: u32 = 2;

/// Longest `Retry-After` a short retry waits out in place; a longer hint
/// moves the chain on at once.
const SHORT_WAIT_MAX_MS: u64 = 6_000;

/// Wait before each wait-class retry when the upstream sent no
/// `Retry-After`; past the end of the table the last wait repeats. It is an
/// interval schedule, not a retry budget.
const WAIT_SCHEDULE_MS: [u64; 5] = [2_000, 6_000, 15_000, 30_000, 60_000];

/// The attempt loop bound of one candidate. Not a budget: no candidate
/// reaches it, because a wait class ends only on an answer, a failure that
/// waiting cannot fix, a cancelled turn or the operator's wait limit, and
/// every other kind ends on its own retry count.
pub(super) const UNBOUNDED_ATTEMPTS: u32 = u32::MAX;

/// How a failed attempt is retried on the same candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RetryKind {
    /// Any other retryable failure: the chain's `max_retries`.
    Ordinary,
    /// HTTP 502, 503, 504 or 529, or an overloaded error body: a wait class.
    Overload,
    /// HTTP 429 already judged retryable: a wait class.
    RateLimited,
}

impl RetryKind {
    /// Whether a failure of this kind is waited out rather than counted.
    pub(super) const fn is_wait_class(self) -> bool {
        matches!(self, Self::Overload | Self::RateLimited)
    }
}

/// Whether another candidate can still take the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    /// A later candidate of this pass, or a candidate waiting for a later
    /// pass, can take the request.
    Alternatives,
    /// No other candidate remains: a wait class is retried without a count.
    Sole,
}

/// Retries one candidate has taken, counted per [`RetryKind`]. Each kind spends
/// only its own budget, so a 502 after several 429s still gets its overload
/// retries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct RetryCounts {
    ordinary: u32,
    overload: u32,
    rate_limited: u32,
    /// Waits for an open circuit's probe.
    circuit: u32,
}

impl RetryCounts {
    /// Retries already taken for failures of `kind`.
    pub(super) const fn taken(&self, kind: RetryKind) -> u32 {
        match kind {
            RetryKind::Ordinary => self.ordinary,
            RetryKind::Overload => self.overload,
            RetryKind::RateLimited => self.rate_limited,
        }
    }

    /// Whether a failure of `kind` may be followed by another attempt on the
    /// same candidate. `hint_ms` is the upstream's `Retry-After`: while
    /// alternatives remain, a wait class retries in place only for hints of
    /// at most [`SHORT_WAIT_MAX_MS`].
    pub(super) fn may_retry(
        &self,
        kind: RetryKind,
        max_retries: u32,
        standing: Standing,
        hint_ms: Option<u64>,
    ) -> bool {
        match kind {
            RetryKind::Ordinary => self.ordinary < max_retries,
            _ if max_retries == 0 => false,
            _ if hint_over_wait_cap(hint_ms).is_some() => false,
            _ if standing == Standing::Sole => true,
            _ => {
                self.taken(kind) < max_retries.min(SHORT_WAIT_RETRIES)
                    && hint_ms.is_none_or(|hint| hint <= SHORT_WAIT_MAX_MS)
            }
        }
    }

    /// Count one retry taken for a failure of `kind`.
    pub(super) const fn record(&mut self, kind: RetryKind) {
        let count = match kind {
            RetryKind::Ordinary => &mut self.ordinary,
            RetryKind::Overload => &mut self.overload,
            RetryKind::RateLimited => &mut self.rate_limited,
        };
        *count = count.saturating_add(1);
    }

    /// Count one wait for an open circuit that reported `retry_in_ms` until
    /// its probe, and return that wait: the probe time, or the wait schedule
    /// when a probe is already in flight (`0`). Returns the wait number too.
    pub(super) fn record_circuit_wait(&mut self, retry_in_ms: u64) -> (u32, u64) {
        self.circuit = self.circuit.saturating_add(1);
        let wait = if retry_in_ms == 0 {
            wait_schedule_ms(self.circuit)
        } else {
            retry_in_ms
        };
        (self.circuit, wait)
    }

    /// Retries taken for failures of any kind.
    pub(super) const fn total(&self) -> u32 {
        self.ordinary
            .saturating_add(self.overload)
            .saturating_add(self.rate_limited)
    }
}

/// The unjittered wait before wait-class retry `retry` (1-based) when the
/// upstream sent no `Retry-After`, never longer than the wait cap
/// ([`liveness::wait_cap`](crate::providers::liveness::wait_cap)).
pub(super) fn wait_schedule_ms(retry: u32) -> u64 {
    let index = usize::try_from(retry.saturating_sub(1)).unwrap_or(usize::MAX);
    // The table is never empty, so the final fallback is never taken.
    let scheduled = WAIT_SCHEDULE_MS
        .get(index)
        .or_else(|| WAIT_SCHEDULE_MS.last())
        .copied()
        .unwrap_or(0);
    crate::providers::liveness::wait_cap().map_or(scheduled, |cap| {
        scheduled.min(u64::try_from(cap.as_millis()).unwrap_or(u64::MAX))
    })
}

/// The wait cap, when the upstream's `Retry-After` `hint_ms` asks for a
/// longer wait than it: the candidate is then given up for this request
/// instead of waited for. `None` for a shorter or absent hint, or with the
/// stall watch off.
pub(super) fn hint_over_wait_cap(hint_ms: Option<u64>) -> Option<Duration> {
    let cap = crate::providers::liveness::wait_cap()?;
    let cap_ms = u64::try_from(cap.as_millis()).unwrap_or(u64::MAX);
    hint_ms.filter(|hint| *hint > cap_ms).map(|_| cap)
}

/// Report a candidate given up for this request because the upstream asked
/// for a wait (`hint_ms`) longer than the wait cap: one log line and one
/// operator line. The chain moves on to its next candidate.
pub(super) fn notice_wait_over_cap(provider_name: &str, model: &str, hint_ms: u64, cap: Duration) {
    let hint_secs = hint_ms.div_ceil(1_000);
    tracing::warn!(
        provider = %redact_provider_text(provider_name),
        model,
        retry_after_ms = hint_ms,
        cap_secs = cap.as_secs(),
        "Provider asked for a wait longer than the wait cap; giving up this provider/model for this request"
    );
    crate::runtime::operator_notice::emit(&format!(
        "{}: the provider is rate limited or overloaded and asked to wait {hint_secs} s, longer than the {} s \
         limit; giving up this model for this request",
        crate::providers::retry_notice::candidate_label(provider_name, model),
        cap.as_secs()
    ));
}

/// The error a request ends with when its last candidate was given up for a
/// wait over the cap, naming the condition and the upstream failure.
pub(super) fn wait_over_cap_message(
    provider_name: &str,
    model: &str,
    hint_ms: u64,
    cap: Duration,
    error: &str,
) -> String {
    redact_provider_text(&format!(
        "{}: rate limited or overloaded; the provider asked to wait {} s, longer than the {} s limit \
         (reliability.provider_stall_secs). Last failure: {error}",
        crate::providers::retry_notice::candidate_label(provider_name, model),
        hint_ms.div_ceil(1_000),
        cap.as_secs()
    ))
}

/// Report a candidate the chain moved on from. `left` is the kind of its last
/// failure and the attempts made up to it. A wait class is not abandoned
/// while it waits for a later pass (`waits_for_pass`); only with retries off
/// (`max_retries = 0`) or a requested wait over the cap does the chain leave
/// it for good.
pub(super) fn log_candidate_left(
    provider_name: &str,
    model: &str,
    left: Option<(RetryKind, u32)>,
    waits_for_pass: bool,
) {
    match left {
        Some((kind, made)) if kind.is_wait_class() && waits_for_pass => {
            tracing::warn!(
                provider = %redact_provider_text(provider_name),
                model,
                attempts = made,
                "Provider rate limit or overload; moving on, the chain comes back after the cool-down"
            );
        }
        Some((RetryKind::RateLimited, made)) => {
            crate::providers::rate_limit::record_exhausted(provider_name);
            tracing::error!(
                provider = %redact_provider_text(provider_name),
                model,
                attempts = made,
                "Provider rate limit; abandoning this candidate (provider retries off, or its wait is over the cap)"
            );
        }
        Some((RetryKind::Overload, made)) => {
            tracing::warn!(
                provider = %redact_provider_text(provider_name),
                model,
                attempts = made,
                "Provider overload; abandoning this candidate (provider retries off, or its wait is over the cap)"
            );
        }
        Some((RetryKind::Ordinary, _)) | None => {}
    }
}

/// A candidate by its position in the chain: (model index, provider index)
/// on the buffered path, (attempt index, 0) on the streaming path. Ordered
/// like the chain is tried.
pub(super) type CandidateId = (usize, usize);

/// The retry settings of a chain, handed to its streaming driver.
#[derive(Debug, Clone, Copy)]
pub(super) struct RetrySettings {
    /// `reliability.provider_retries`.
    pub(super) max_retries: u32,
    /// The floor of the local backoff.
    pub(super) base_backoff_ms: u64,
    /// `reliability.provider_wait_max_secs`; `None` sets no limit.
    pub(super) wait_limit: Option<Duration>,
}

/// One request reached the operator's provider wait limit.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("provider wait limit of {limit_secs} s reached (operator setting reliability.provider_wait_max_secs)")]
pub(super) struct ProviderWaitLimitReached {
    limit_secs: u64,
}

/// The passes of one request over its chain.
///
/// The first pass tries every candidate. A candidate that failed with a wait
/// class and moved on is kept with the instant its wait ends; when the pass
/// ends without an answer, the chain waits for the earliest of those and runs
/// another pass over the candidates whose wait has ended. A candidate that
/// failed for another reason is not tried again. The request fails only when
/// a pass ends with no candidate waiting.
#[derive(Debug)]
pub(super) struct ChainPasses {
    /// The operator's limit on the request's total wait; `None` sets none.
    limit: Option<Duration>,
    /// Time this request has spent waiting out wait classes.
    waited: Duration,
    /// Passes started after the first one.
    later: u32,
    /// The candidates this pass tries, in chain order; `None` on the first
    /// pass, which tries every candidate.
    selected: Option<Vec<CandidateId>>,
    /// Candidates waiting for a later pass, with the instant each wait ends
    /// and the class of the failure that made it wait.
    waiting: Vec<(CandidateId, Instant, ProviderWaitClass)>,
}

impl ChainPasses {
    /// The passes of a request whose total wait is limited to `limit`.
    pub(super) const fn new(limit: Option<Duration>) -> Self {
        Self {
            limit,
            waited: Duration::ZERO,
            later: 0,
            selected: None,
            waiting: Vec::new(),
        }
    }

    /// Refuse a wait of `wait_ms` that would take the request past the
    /// operator's limit. Without a limit every wait is allowed.
    pub(super) fn check_wait(&self, wait_ms: u64) -> Result<(), ProviderWaitLimitReached> {
        match self.limit {
            Some(limit) if self.waited.saturating_add(Duration::from_millis(wait_ms)) > limit => {
                Err(ProviderWaitLimitReached {
                    limit_secs: limit.as_secs(),
                })
            }
            _ => Ok(()),
        }
    }

    /// Count `wait_ms` of waiting.
    pub(super) const fn add_waited(&mut self, wait_ms: u64) {
        self.waited = self.waited.saturating_add(Duration::from_millis(wait_ms));
    }

    /// [`check_wait`](Self::check_wait), then count the wait.
    pub(super) fn admit_wait(&mut self, wait_ms: u64) -> Result<(), ProviderWaitLimitReached> {
        self.check_wait(wait_ms)?;
        self.add_waited(wait_ms);
        Ok(())
    }

    /// The wait left before the operator's limit; `None` without a limit.
    pub(super) fn wait_room(&self) -> Option<Duration> {
        self.limit.map(|limit| limit.saturating_sub(self.waited))
    }

    /// The error for a request that reached the limit; `None` without one.
    pub(super) fn limit_reached(&self) -> Option<ProviderWaitLimitReached> {
        self.limit.map(|limit| ProviderWaitLimitReached {
            limit_secs: limit.as_secs(),
        })
    }

    /// Whether this pass tries `candidate`.
    pub(super) fn includes(&self, candidate: CandidateId) -> bool {
        self.selected
            .as_ref()
            .is_none_or(|selected| selected.contains(&candidate))
    }

    /// Whether another candidate can still take the request when `candidate`
    /// fails. `last_in_chain` says whether it is the chain's last candidate,
    /// which decides on the first pass.
    pub(super) fn standing(&self, candidate: CandidateId, last_in_chain: bool) -> Standing {
        let last = self
            .selected
            .as_ref()
            .map_or(last_in_chain, |selected| selected.last() == Some(&candidate));
        if last && self.waiting.is_empty() {
            Standing::Sole
        } else {
            Standing::Alternatives
        }
    }

    /// The retry number a wait without `Retry-After` is scheduled by when a
    /// candidate moves on: the pass number, so passes back off along
    /// [`wait_schedule_ms`].
    pub(super) const fn pass_retry(&self) -> u32 {
        self.later.saturating_add(1)
    }

    /// Keep `candidate`, which failed with `class`, for a later pass once
    /// `wait_ms` has passed.
    pub(super) fn wait_for_pass(&mut self, candidate: CandidateId, wait_ms: u64, class: ProviderWaitClass) {
        let now = Instant::now();
        // A wait beyond the clock's range is kept as the farthest instant
        // the clock holds (more than a century), never as "ready now".
        let ready = now
            .checked_add(Duration::from_millis(wait_ms))
            .or_else(|| now.checked_add(Duration::from_secs(u64::from(u32::MAX))))
            .unwrap_or(now);
        match self.waiting.iter_mut().find(|(waiting, _, _)| *waiting == candidate) {
            Some((_, at, kept)) => {
                *at = (*at).max(ready);
                *kept = class;
            }
            None => self.waiting.push((candidate, ready, class)),
        }
    }

    /// Whether `candidate` waits for a later pass.
    pub(super) fn waits(&self, candidate: CandidateId) -> bool {
        self.waiting.iter().any(|(waiting, _, _)| *waiting == candidate)
    }

    /// Whether a candidate waits for a later pass.
    pub(super) const fn has_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// The wait before the next pass, or `None` when no candidate waits and
    /// the chain has failed.
    pub(super) fn next_pass_wait(&self) -> Option<Duration> {
        let earliest = self.waiting.iter().map(|(_, at, _)| *at).min()?;
        Some(earliest.saturating_duration_since(Instant::now()))
    }

    /// The candidate whose wait ends first, which the next pass tries, and
    /// the class of its failure.
    pub(super) fn next_pass_first(&self) -> Option<(CandidateId, ProviderWaitClass)> {
        self.waiting
            .iter()
            .min_by_key(|(_, at, _)| *at)
            .map(|(candidate, _, class)| (*candidate, *class))
    }

    /// Start the next pass over the candidates whose wait has ended.
    pub(super) fn start_next_pass(&mut self) {
        let now = Instant::now();
        let (ready, waiting): (Vec<_>, Vec<_>) = self.waiting.drain(..).partition(|(_, at, _)| *at <= now);
        self.waiting = waiting;
        let mut selected: Vec<CandidateId> = ready.into_iter().map(|(candidate, _, _)| candidate).collect();
        selected.sort_unstable();
        self.selected = Some(selected);
        self.later = self.later.saturating_add(1);
    }
}

// ── Failure trail ────────────────────────────────────────────────────────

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
pub(super) struct FailureLog {
    /// `(provider, model, line)`.
    lines: Vec<(String, String, String)>,
    dropped: usize,
}

impl FailureLog {
    pub(super) const fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.dropped == 0
    }

    pub(super) fn render(&self) -> String {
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

pub(super) fn push_failure(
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
pub(super) fn push_unavailable(unavailable: &mut Vec<(String, String)>, (provider_name, reason): (String, String)) {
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
pub(super) fn push_failed_attempt(
    attempts: &mut Vec<crate::llm::route_decision::ProviderAttempt>,
    attempt: crate::llm::route_decision::ProviderAttempt,
) {
    let (provider, model) = (attempt.provider.clone(), attempt.model.clone());
    push_recent(attempts, attempt, |kept| {
        kept.provider == provider && kept.model == model
    });
}
