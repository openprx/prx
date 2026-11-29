//! Retry waits and the notices that show them, for the four buffered
//! failover loops of the reliable provider and its streaming driver.

use super::super::rate_limit::{self, MAX_HONORED_RETRY_AFTER_MS};
use super::super::retry_notice::{ProviderRetryClass, ProviderRetryNotice};
use super::ReliableProvider;
use super::retry_policy::{RetryKind, rate_limit_wait_ms, retry_budget};
use super::wait::{RetryWait, overload_wait_ms, parse_retry_after_ms, plan_retry_wait};
use crate::security::redaction::redact_provider_text;
use std::time::Duration;

/// The operator notice for overload retry `retry` (1-based) out of `total`.
fn notice_overload_retry(retry: u32, total: u32) -> String {
    format!("Provider overloaded; retrying ({retry}/{total}).")
}

/// Show retry `retry` of the same candidate after a `class` failure, waiting
/// `wait_ms`. Outside the TUI an overload or rate-limit retry
/// (`overload_total` set) prints its overload line and a timeout retry a
/// timeout line; other retries print nothing there.
pub(super) fn notice_retry(retry: u32, class: ProviderRetryClass, wait_ms: u64, overload_total: Option<u32>) {
    let fallback_text = overload_total
        .map(|total| notice_overload_retry(retry, total))
        .or_else(|| {
            (class == ProviderRetryClass::Timeout).then(|| format!("Provider timed out; retrying (attempt {retry})."))
        });
    crate::runtime::operator_notice::emit_provider_retry(
        ProviderRetryNotice::Retry {
            attempt: retry,
            class,
            wait_ms,
        },
        fallback_text.as_deref(),
    );
}

/// Show that the chain moves on to `provider_name` with `model` after an
/// earlier candidate failed. Shown in the TUI only.
pub(super) fn notice_fallback(provider_name: &str, model: &str) {
    crate::runtime::operator_notice::emit_provider_retry(
        ProviderRetryNotice::Fallback {
            next: super::super::retry_notice::candidate_label(provider_name, model),
        },
        None,
    );
}

/// The class a retry of `kind` after `err` is shown with.
fn retry_class(kind: RetryKind, err: &anyhow::Error) -> ProviderRetryClass {
    match kind {
        RetryKind::RateLimited => ProviderRetryClass::RateLimit,
        RetryKind::Overload => ProviderRetryClass::ServerError,
        RetryKind::Ordinary => ProviderRetryClass::of_error(err),
    }
}

impl ReliableProvider {
    /// Emit rate-limit telemetry, publish the cool-down to the shared gate and
    /// sleep before the next attempt on the same candidate.
    ///
    /// Returns `false` when the upstream asked for longer than
    /// [`MAX_HONORED_RETRY_AFTER_MS`], meaning this candidate must be abandoned
    /// rather than retried after a truncated (and therefore useless) wait.
    pub(super) async fn wait_before_retry(&self, ctx: &RetryContext<'_>, backoff_ms: u64, err: &anyhow::Error) -> bool {
        let hint_ms = parse_retry_after_ms(err);
        if ctx.rate_limited {
            rate_limit::record_rate_limited(ctx.provider_name, ctx.model, false, hint_ms.is_some());
        }
        if ctx.kind == RetryKind::Overload {
            let wait = overload_wait_ms(ctx.attempt, hint_ms);
            tracing::warn!(
                provider = %redact_provider_text(ctx.provider_name),
                model = ctx.model,
                attempt = ctx.attempt,
                wait_ms = wait,
                retry_after_ms = hint_ms,
                reason = ctx.failure_reason,
                "Provider overloaded, retrying"
            );
            notice_retry(
                ctx.attempt,
                ProviderRetryClass::ServerError,
                wait,
                Some(retry_budget(self.max_retries, RetryKind::Overload, ctx.is_last)),
            );
            self.rate_limit_gate.note_rate_limited(ctx.gate_key, wait);
            tokio::time::sleep(Duration::from_millis(wait)).await;
            return true;
        }
        // A 429 without `Retry-After` follows the rate-limit schedule; with a
        // hint the hint decides, up to the honored ceiling.
        let plan = match (ctx.kind, hint_ms) {
            (RetryKind::RateLimited, None) if ctx.is_last => RetryWait::Sleep(rate_limit_wait_ms(ctx.attempt)),
            (RetryKind::RateLimited, None) => RetryWait::Sleep(overload_wait_ms(ctx.attempt, None)),
            _ => plan_retry_wait(backoff_ms, err),
        };
        match plan {
            RetryWait::HintExceedsCap(requested_ms) => {
                tracing::warn!(
                    provider = %redact_provider_text(ctx.provider_name),
                    model = ctx.model,
                    requested_retry_after_ms = requested_ms,
                    max_honored_ms = MAX_HONORED_RETRY_AFTER_MS,
                    reason = ctx.failure_reason,
                    "Upstream Retry-After exceeds the honored ceiling; abandoning this candidate instead of waiting a truncated interval"
                );
                // Still publish the real cool-down: other in-flight requests
                // must not keep hammering a provider that just asked for a very
                // long pause, even though this request gives up on it.
                self.rate_limit_gate.note_rate_limited(ctx.gate_key, requested_ms);
                false
            }
            RetryWait::Sleep(wait) => {
                tracing::warn!(
                    provider = %redact_provider_text(ctx.provider_name),
                    model = ctx.model,
                    attempt = ctx.attempt,
                    backoff_ms = wait,
                    retry_after_ms = hint_ms,
                    reason = ctx.failure_reason,
                    error = ctx.error_detail,
                    "Provider call failed, retrying"
                );
                notice_retry(
                    ctx.attempt,
                    retry_class(ctx.kind, err),
                    wait,
                    (ctx.kind == RetryKind::RateLimited)
                        .then(|| retry_budget(self.max_retries, RetryKind::RateLimited, ctx.is_last)),
                );
                if ctx.rate_limited {
                    self.rate_limit_gate.note_rate_limited(ctx.gate_key, wait);
                }
                tokio::time::sleep(Duration::from_millis(wait)).await;
                true
            }
        }
    }

    /// Park until the shared cool-down of the member keyed `gate_key` (named
    /// `provider_name` in logs) has elapsed.
    pub(super) async fn await_rate_limit_gate(&self, provider_name: &str, gate_key: &str, model: &str) {
        if let Some(deferred_ms) = self.rate_limit_gate.wait_until_clear(gate_key, provider_name).await {
            tracing::warn!(
                provider = %redact_provider_text(provider_name),
                model,
                deferred_ms,
                "Deferred behind the shared provider rate-limit cool-down"
            );
        }
    }
}

/// Shared inputs for one retry decision, kept in a struct so the four
/// non-streaming failover loops call an identical code path.
pub(super) struct RetryContext<'a> {
    pub(super) provider_name: &'a str,
    /// The member's rate-limit gate key ([`member_key`](super::member_key)).
    pub(super) gate_key: &'a str,
    pub(super) model: &'a str,
    /// 1-based number of the retry this failure triggers, counted within its
    /// [`RetryKind`]: the overload schedule and notices count overload retries
    /// only, the rate-limit schedule counts rate-limit retries only.
    pub(super) attempt: u32,
    pub(super) failure_reason: &'static str,
    pub(super) error_detail: &'a str,
    pub(super) rate_limited: bool,
    /// How the failure is retried; see [`RetryKind`].
    pub(super) kind: RetryKind,
    /// Whether this candidate is the last one of the chain.
    pub(super) is_last: bool,
}
