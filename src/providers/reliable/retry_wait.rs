//! Retry waits and the notices that show them, for the four buffered
//! failover loops of the reliable provider and its streaming driver.
//!
//! Every wait here is a plain sleep with no lock held. A buffered wait ends
//! when the caller drops the request future (the turn engine selects the
//! provider call against the turn's cancel token); a streaming wait is
//! raced against the closing of the stream's receiver by the driver.

use super::super::rate_limit::{self, RateLimitGate};
use super::super::retry_notice::{
    ProviderRetryClass, ProviderRetryNotice, ProviderWait, ProviderWaitClass, candidate_label,
};
use super::ReliableProvider;
use super::retry_policy::{
    CandidateId, ChainPasses, ProviderWaitLimitReached, RetryCounts, RetryKind, Standing, hint_over_wait_cap,
    notice_wait_over_cap,
};
use super::wait::{plan_retry_wait, wait_class_wait_ms};
use crate::security::redaction::redact_provider_text;
use std::time::Duration;
use tokio::time::Instant;

/// A shared cool-down shorter than this defers the request without a notice:
/// the release spread after a request's own wait is that short.
const SHOWN_GATE_WAIT: Duration = Duration::from_secs(1);

/// The first "still waiting" line of a long wait; later lines follow at
/// doubling marks (60, 120, 240 s ...). It ends nothing.
const PROGRESS_FIRST: Duration = Duration::from_secs(60);

/// Show retry `retry` of the same candidate after an ordinary `class`
/// failure, waiting `wait_ms`. Outside the TUI a timeout retry prints a
/// timeout line; other ordinary retries print nothing there.
pub(super) fn notice_retry(retry: u32, class: ProviderRetryClass, wait_ms: u64) {
    let fallback_text =
        (class == ProviderRetryClass::Timeout).then(|| format!("Provider timed out; retrying (attempt {retry})."));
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
            next: candidate_label(provider_name, model),
        },
        None,
    );
}

/// The wait class a failure of `kind` is shown with.
pub(super) const fn wait_class_of(kind: RetryKind) -> ProviderWaitClass {
    match kind {
        RetryKind::Overload => ProviderWaitClass::Overload,
        RetryKind::RateLimited | RetryKind::Ordinary => ProviderWaitClass::RateLimit,
    }
}

/// Show a wait of `wait_ms` for `class` before retry `retry` (0: before a
/// deferred first attempt) of `candidate` (a [`candidate_label`]), and
/// return it. The TUI shows a rate limit or an overload as a retry line and
/// the other classes as the wait's own line.
fn show_wait(class: ProviderWaitClass, retry: u32, wait_ms: u64, candidate: &str) -> ProviderWait {
    let wait = ProviderWait::starting_now(class, retry, wait_ms, candidate.to_owned());
    tracing::warn!(
        class = class.as_str(),
        retry,
        wait_ms,
        retry_at = %wait.retry_at.to_rfc3339(),
        "Waiting for the provider before the next request"
    );
    let retry_notice = matches!(class, ProviderWaitClass::RateLimit | ProviderWaitClass::Overload).then(|| {
        ProviderRetryNotice::Retry {
            attempt: retry,
            class: class.retry_class(),
            wait_ms,
        }
    });
    crate::runtime::operator_notice::emit_provider_wait(&wait, retry_notice);
    wait
}

/// Run `future`, the wait shown as `wait`, and tell the stderr surfaces how
/// long is left at [`PROGRESS_FIRST`] and doubling marks after it.
async fn shown_while<F: Future>(wait: &ProviderWait, future: F) -> F::Output {
    tokio::pin!(future);
    let started = Instant::now();
    let total = Duration::from_millis(wait.wait_ms);
    let mut mark = PROGRESS_FIRST;
    loop {
        let Some(at) = started.checked_add(mark) else {
            return future.await;
        };
        tokio::select! {
            biased;
            output = &mut future => return output,
            () = tokio::time::sleep_until(at) => {
                let left = total.saturating_sub(started.elapsed());
                if !left.is_zero() {
                    crate::runtime::operator_notice::emit_provider_wait_progress(
                        wait,
                        u64::try_from(left.as_millis()).unwrap_or(u64::MAX),
                    );
                }
                mark = mark.saturating_mul(2);
            }
        }
    }
}

/// Show and sleep out a wait of `wait_ms` for `class` before retry `retry`
/// of `candidate`, counted against the request's wait limit; a wait past the
/// operator's limit is not started. It ends early only when the caller drops
/// it.
pub(super) async fn wait_out(
    passes: &mut ChainPasses,
    class: ProviderWaitClass,
    retry: u32,
    wait_ms: u64,
    candidate: &str,
) -> Result<(), ProviderWaitLimitReached> {
    passes.admit_wait(wait_ms)?;
    let wait = show_wait(class, retry, wait_ms, candidate);
    shown_while(&wait, tokio::time::sleep(Duration::from_millis(wait_ms))).await;
    Ok(())
}

/// Park until the shared cool-down kept under `gate_key` for `provider_name`
/// with `model` has elapsed, showing a cool-down of a second or more. The
/// wait is as long as the upstream asked for and counts against the
/// request's wait limit; only with an operator limit is it cut at that
/// limit. It ends early only when the caller drops it.
pub(super) async fn wait_out_gate(
    gate: &RateLimitGate,
    passes: &mut ChainPasses,
    gate_key: &str,
    provider_name: &str,
    model: &str,
) -> Result<(), ProviderWaitLimitReached> {
    let remaining = gate.cooldown_remaining(gate_key);
    if let Some(remaining) = remaining {
        passes.check_wait(u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX))?;
    }
    let shown = remaining
        .filter(|remaining| *remaining >= SHOWN_GATE_WAIT)
        .map(|remaining| {
            show_wait(
                ProviderWaitClass::SharedCooldown,
                0,
                u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX),
                &candidate_label(provider_name, model),
            )
        });
    let clear = gate.wait_until_clear(gate_key, provider_name);
    let deferred = match passes.wait_room().zip(passes.limit_reached()) {
        None => match &shown {
            Some(wait) => shown_while(wait, clear).await,
            None => clear.await,
        },
        Some((room, limit)) => {
            let bounded = tokio::time::timeout(room, clear);
            let outcome = match &shown {
                Some(wait) => shown_while(wait, bounded).await,
                None => bounded.await,
            };
            outcome.map_err(|_| limit)?
        }
    };
    if let Some(deferred_ms) = deferred {
        passes.add_waited(deferred_ms);
        tracing::warn!(
            provider = %redact_provider_text(provider_name),
            model,
            deferred_ms,
            "Deferred behind the shared provider rate-limit cool-down"
        );
    }
    Ok(())
}

/// The candidate a buffered loop is working on.
pub(super) struct WaitTarget<'a> {
    pub(super) provider_name: &'a str,
    /// The member's rate-limit gate key ([`member_key`](super::member_key)).
    pub(super) gate_key: &'a str,
    pub(super) model: &'a str,
    pub(super) candidate: CandidateId,
}

impl WaitTarget<'_> {
    fn label(&self) -> String {
        candidate_label(self.provider_name, self.model)
    }
}

impl ReliableProvider {
    /// Emit rate-limit telemetry, publish the cool-down to the shared gate and
    /// sleep before the next attempt on the same candidate. A wait class
    /// waits the upstream's `Retry-After` uncut, else the wait schedule.
    pub(super) async fn wait_before_retry(
        &self,
        passes: &mut ChainPasses,
        ctx: &RetryContext<'_>,
        backoff_ms: u64,
        err: &anyhow::Error,
    ) -> Result<(), ProviderWaitLimitReached> {
        let target = ctx.target;
        if ctx.rate_limited {
            rate_limit::record_rate_limited(target.provider_name, target.model, false, ctx.hint_ms.is_some());
        }
        if ctx.kind.is_wait_class() {
            let wait = wait_class_wait_ms(ctx.attempt, backoff_ms, ctx.hint_ms);
            tracing::warn!(
                provider = %redact_provider_text(target.provider_name),
                model = target.model,
                attempt = ctx.attempt,
                wait_ms = wait,
                retry_after_ms = ctx.hint_ms,
                reason = ctx.failure_reason,
                "Provider rate limited or overloaded; waiting before the retry"
            );
            self.rate_limit_gate.note_rate_limited(target.gate_key, wait);
            return wait_out(passes, wait_class_of(ctx.kind), ctx.attempt, wait, &target.label()).await;
        }
        let wait = plan_retry_wait(backoff_ms, err);
        tracing::warn!(
            provider = %redact_provider_text(target.provider_name),
            model = target.model,
            attempt = ctx.attempt,
            backoff_ms = wait,
            retry_after_ms = ctx.hint_ms,
            reason = ctx.failure_reason,
            error = ctx.error_detail,
            "Provider call failed, retrying"
        );
        notice_retry(ctx.attempt, ProviderRetryClass::of_error(err), wait);
        tokio::time::sleep(Duration::from_millis(wait)).await;
        Ok(())
    }

    /// A wait-class failure that is not retried in place: publish its
    /// cool-down to the shared gate and keep the candidate for a later pass
    /// (unless retries are off). A `Retry-After` past the wait cap is not
    /// waited for: the candidate is given up for this request.
    pub(super) fn leave_for_pass(&self, passes: &mut ChainPasses, ctx: &RetryContext<'_>, backoff_ms: u64) {
        let target = ctx.target;
        if ctx.rate_limited {
            rate_limit::record_rate_limited(target.provider_name, target.model, false, ctx.hint_ms.is_some());
        }
        if let Some((hint, cap)) = ctx.hint_ms.zip(hint_over_wait_cap(ctx.hint_ms)) {
            notice_wait_over_cap(target.provider_name, target.model, hint, cap);
            return;
        }
        let wait = wait_class_wait_ms(passes.pass_retry(), backoff_ms, ctx.hint_ms);
        self.rate_limit_gate.note_rate_limited(target.gate_key, wait);
        if self.max_retries > 0 {
            passes.wait_for_pass(target.candidate, wait, wait_class_of(ctx.kind));
        }
    }

    /// The candidate's circuit is open for `retry_in_ms`. The only candidate
    /// left waits for the probe and returns `true` (try again); with
    /// alternatives the candidate waits for a later pass and the chain moves
    /// on (`false`), as it does with retries off.
    pub(super) async fn wait_out_circuit(
        &self,
        passes: &mut ChainPasses,
        target: &WaitTarget<'_>,
        standing: Standing,
        retries: &mut RetryCounts,
        retry_in_ms: u64,
    ) -> Result<bool, ProviderWaitLimitReached> {
        if self.max_retries == 0 {
            return Ok(false);
        }
        let (retry, wait) = retries.record_circuit_wait(retry_in_ms);
        if standing == Standing::Sole {
            wait_out(passes, ProviderWaitClass::CircuitOpen, retry, wait, &target.label()).await?;
            return Ok(true);
        }
        passes.wait_for_pass(target.candidate, wait, ProviderWaitClass::CircuitOpen);
        Ok(false)
    }

    /// Wait for the next pass over the chain of `models`, or return `false`
    /// when no candidate waits and the chain has failed.
    pub(super) async fn wait_for_next_pass(
        &self,
        passes: &mut ChainPasses,
        models: &[&str],
    ) -> Result<bool, ProviderWaitLimitReached> {
        let Some(wait) = passes.next_pass_wait() else {
            return Ok(false);
        };
        let (class, label) = passes
            .next_pass_first()
            .and_then(|((model_index, provider_index), class)| {
                let member = self.providers.get(provider_index)?;
                Some((class, candidate_label(&member.name, models.get(model_index)?)))
            })
            .unwrap_or((ProviderWaitClass::RateLimit, String::new()));
        let retry = passes.pass_retry();
        wait_out(
            passes,
            class,
            retry,
            u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
            &label,
        )
        .await?;
        passes.start_next_pass();
        Ok(true)
    }

    /// Park until the shared cool-down of the member keyed `gate_key` (named
    /// `provider_name` in logs) has elapsed.
    pub(super) async fn await_rate_limit_gate(
        &self,
        passes: &mut ChainPasses,
        provider_name: &str,
        gate_key: &str,
        model: &str,
    ) -> Result<(), ProviderWaitLimitReached> {
        wait_out_gate(&self.rate_limit_gate, passes, gate_key, provider_name, model).await
    }

    /// The error of a request that reached the operator's wait limit, with
    /// the attempts it made.
    pub(super) fn wait_limit_failure(
        &self,
        limit: ProviderWaitLimitReached,
        failures: &super::FailureLog,
    ) -> anyhow::Error {
        let message = format!("{limit}. Attempts:\n{}", failures.render());
        if self.circuit_breaker.is_some() {
            anyhow::anyhow!(redact_provider_text(&message))
        } else {
            anyhow::anyhow!(message)
        }
    }
}

/// Shared inputs for one retry decision, kept in a struct so the four
/// non-streaming failover loops call an identical code path.
pub(super) struct RetryContext<'a> {
    pub(super) target: &'a WaitTarget<'a>,
    /// 1-based number of the retry this failure triggers, counted within its
    /// [`RetryKind`]: the wait schedule and notices count retries of that
    /// kind only.
    pub(super) attempt: u32,
    pub(super) failure_reason: &'static str,
    pub(super) error_detail: &'a str,
    pub(super) rate_limited: bool,
    /// How the failure is retried; see [`RetryKind`].
    pub(super) kind: RetryKind,
    /// The upstream's `Retry-After`, when it sent one.
    pub(super) hint_ms: Option<u64>,
}
